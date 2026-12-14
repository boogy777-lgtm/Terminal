FOUNDATION|Specification 0.7, repository boundaries, directory skeleton and pinned workflow are the current delivery; implementation below is pending.
P0-CORE|Create the first Cargo workspace with domain/application/runtime and a minimal deterministic candle graph; prove headless operation and dependency boundaries.
P0-LIBRARIES|Pin compatible libraries/features, verify Yata numerical contracts and long-period bounds, and measure and establish alloc/realloc/bytes/latency budgets for the selected profile.
P0-YANDEX|Register Terminal OAuth externally; test Android LoginSDK and Desktop PKCE, vault, app-folder scope, refresh capability, callback and bounded file roundtrip on target devices.
P0-DESKTOP|Build GPUI plus GPUI Kit with two views reading one snapshot; verify chart interactions before committing to a renderer implementation.
P0-ANDROID|Migrate Java bootstrap to Kotlin/Compose in a separate verified change; integrate UniFFI, lifecycle, cancellation and ABI packaging while preserving a runnable APK.
P0-DATA|Probe Finam/MOEX contracts with authorized access; record actual capabilities, coverage, delay, finality and initial history seed; do not place orders.
P0-DSH|Connect one Harness tool to the same Rust snapshot; stopping Harness must not stop analysis.
P0-RELEASE|Choose production signing and update manifest trust scheme; determine transition from the existing debug APK before promising an in-place update.
P1|Implement provider routes, durable journal/checkpoints, R01-R04, templates/instances and automatic recovery after a 24-hour closure; accept AT-43..AT-55.
P1-ARCHIVE|Implement optional ArchiveStore, bounded SQLite history segments, durable archive outbox, single-writer manifest generations, read-back verification and isolated restore; accept AT-61..74.
P1-ENGINE|Implement compiled registry/kernels and admission budgets; verify alloc/realloc, overflow, replay and lifecycle contracts AT-75..87; use Vec capacity reuse and complete input-dependency invalidation.
P2|Add R05-R09/META and native event/context views; connect Android to headless runtime; verify degraded modes and notifications.
P3|Implement hypothesis/model registry, calibration and research jobs with reproducible data provenance.
P4|Complete workspaces, configuration activation, AI panel and verified GitHub updates/migrations; accept both platform deliveries.
GATE|The canonical detailed phase criteria and acceptance cases remain in docs/Trading_Terminal_Specification.md sections 15-16; this roadmap is the implementation entrypoint.
P0-STORAGE|Implement one rusqlite Connection owned by a DB worker; use prepared batch writes, indexed bounded history reads, crash-consistent cursor/state/outbox and measured journal settings under DATA-07 and AT-87.
P0-PROVIDER-CLIENTS|Select official Finam transport/contracts for shared Rust; probe access/limits without order permissions; isolate optional TradingView backends and verify partial-result/reconnect behavior.
P1-POSITIONING|Implement FUTOI participant_positions, availability-aware history and deterministic positioning widgets/metrics under POS-01..07 and AT-92..94.
P0-STARTUP|Build staged loading on the existing runtime scheduler; measure shell/cache/chart/analytics/risk/AI readiness independently and preserve one DB writer.
P0-LOCAL-AI|Prove optional llama.cpp/Rust/Android ABI and deterministic tool proposals on a small selected GGUF; package download, budget/lifecycle and risk-validator gates precede enabling the model.
