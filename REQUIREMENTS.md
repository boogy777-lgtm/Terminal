product:Develop Trading Intelligence Terminal according to the registered specification; current repository contains an Android bootstrap only|user;spec.terminal|product
architecture:Preserve Graph + Event Bus + Template / Instance with shared Rust core and hexagonal boundaries|user;spec.terminal|architecture
providers:Provide configurable adapters for Finam Trade API and MOEX ISS; retain TradingView as a conditional integration with explicit capabilities|user 2026-12-14|data/providers
tradingview:Study the three named community Rust clients; choose a concrete optional backend only after source/version/completeness/access checks; an official public data contract is not established|user 2026-12-15;research-material/user-request-data-ai-startup-2026-12-15.txt|data/providers/tradingview
recovery:After complete process shutdown and reopening a day later, restore state, fetch missing available data, recompute dependent analytics, and report actual freshness|user 2026-12-14|runtime/recovery
updates:Design application updates from GitHub Releases with platform compatibility and recoverable state migration|user 2026-12-14|distribution/updates
delivery:Upload the updated specification, repository rules, folder structure, and workflow rules from another user repository into Terminal|user 2026-12-14|repository
preserve:Preserve the existing Android application and its build entrypoint during foundation setup|delivery scope|repository/android
spec.terminal:docs/Trading_Terminal_Specification.md|specification 0.7|*
spec.repository:docs/REPOSITORY_RULES.md|project rules|*
spec.distribution:docs/DISTRIBUTION.md|release and updater boundary|distribution
spec.roadmap:docs/ROADMAP.md|implementation milestones|product
spec.contracts:docs/CONTRACTS.md|contract routing|architecture
spec.acceptance:docs/ACCEPTANCE.md|acceptance routing|product
spec.validation:docs/VALIDATION.md|foundation verification evidence|repository
accept.foundation:Remote Terminal contains the reviewed foundation; checks and remaining implementation work are reported distinctly|user delivery scope|repository
yandex.reference:Study Aquilum Yandex authorization and reuse applicable mechanisms with independently selected libraries|user 2026-12-14;research-material/user-request-yandex-engine-2026-12-14.txt|integration/yandex
history.archive:Design optional Yandex integration for storing permitted historical data with verified restore and separate local state|user 2026-12-14;spec.terminal section 11.3|data/archive
engine.flexibility:Design flexible engines and reusable library contracts while preserving Graph/Event Bus/Template and one runtime owner|user 2026-12-14;spec.terminal section 5.1|architecture
engine.allocations:Minimize allocations through typed state, reserved/reused Vec and measured profile budgets established on P0; no universal zero-allocation requirement|user 2026-12-14;spec.terminal section 5.1 and NFR-07..10|runtime/performance
accept.archive-engine:Updated canonical design identifies actual Aquilum behavior, selected libraries, archive/auth contracts and allocation acceptance without claiming unimplemented runtime results|current user scope;spec.terminal AT-61..84|architecture
personal-use:Terminal is a personal application with one active writer; concurrent archive/database writers are out of scope and devices continue sequentially|user 2026-12-15;research-material/user-request-personal-performance-2026-12-15.txt|runtime,data/archive
performance.reference:Study merged OpenECraft performance PRs and actual Vec/data-layout/rusqlite code; separate observations and author benchmarks from Terminal design or measurements|user 2026-12-15|runtime/performance
accept.personal-performance:Canonical specification and examples reflect the personal writer model, audited performance mechanisms, explicit remaining P0 measurements and preserved recovery correctness|current user scope;spec.terminal PERF-01..04 and AT-85..87|architecture
lean.primary-provider:Finam is the preferred candidate because the user already has an account; retain configurable provider boundaries|user 2026-12-15;research-material/user-request-finam-sdk-2026-12-15.txt|data/providers/finam
finam.sdk:Select the suitable transport and use official Finam SDK/contracts; distinguish an official SDK from a locally generated Rust client or a community wrapper|user 2026-12-15|data/providers/finam
participant-positioning:Provide a MOEX adapter chart and deterministic analysis of long/short positions of physical persons and legal entities with documented aggregation/availability semantics|user 2026-12-15|analytics/positioning
startup:Use staged asynchronous resource loading to shorten useful startup while exposing actual readiness|user 2026-12-15|runtime/startup
local-ai:Provide separately downloadable local model packages; AI uses deterministic algorithms/tools and risk controls rather than independently calculating all market analysis|user 2026-12-15|integration/ai
accept.data-ai-startup:Canonical design identifies library defects and official provider semantics, defines FUTOI chart/startup/local-model/risk contracts and clearly separates future runtime gates|current user scope;spec.terminal AT-88..100|architecture
execution.current:Record the accepted first Finam working scenario in docs/ROADMAP.md; do not implement it. Acceptance of the plan does not authorize implementation; wait for a separate explicit instruction|user 2026-12-15;research-material/user-request-finam-plan-2026-12-15.txt|*
