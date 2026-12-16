ACCEPT-01|Canonical acceptance list: Trading_Terminal_Specification.md section 16, AT-01 through AT-110.
ACCEPT-02|Document and foundation checks do not prove runtime, provider, Android FFI or updater behavior.
ACCEPT-03|Target evidence for P0/P4 must identify OS/device, toolchain, dependencies, dataset, command and observed result.
ACCEPT-04|Provider access and depth must be measured for the actual entitlement; a mock cannot establish live access rights or market delay.
ACCEPT-05|Recovery fixtures must include a 24-hour gap, forming bar, source correction, duplicate delivery, mid-backfill crash and concurrent live arrival.
ACCEPT-06|Updater fixtures must cover corruption, incompatible schema, installer refusal, interrupted migration and safe rollback; avoid production credentials in fixtures.
ACCEPT-07|Yandex auth/archive acceptance AT-61..74 requires target OAuth and failure-injection evidence; a static source audit or mock does not establish access to a user's account.
ACCEPT-08|Engine/persistence acceptance AT-75..87 includes a P0-established allocator budget, complete dependency semantics, Vec capacity reuse, single-worker SQL batches/range indexes and lifecycle checks; JVM/C/other-thread memory needs separate measurements.
ACCEPT-09|TradingView/Finam/FUTOI, progressive startup and local AI/risk acceptance are AT-88..100; static API/schema review is not an entitlement probe or runtime measurement.
ACCEPT-10|C40..42, AT-101..110: new contract tests are pending. Compare synchronized snapshots, revisions, availability, workloads, candidate isolation, authorization and rollback against the active baseline.
