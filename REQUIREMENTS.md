product:Develop Trading Intelligence Terminal according to the registered specification|user;spec.terminal|product
product.completion:Continue autonomously against specification 0.6 with automated architecture guards and evidence for each acceptance criterion|research-material/user-request-completion-2026-12-15.txt;spec.terminal;spec.acceptance|product
android.viewer:Create an Android application with autonomy to simplify or reorder the plan; prioritize an installable market viewer backed by shared analytics|user;research-material/user-request-android.txt|repository/android
accept.android:Debug APK with clearly distinguished demo and MOEX daily data, instrument selection, local preferences and an interactive chart backed by tested shared Rust calculations|android.viewer|repository/android
android.multiscale:Autonomous swarm to advance Terminal; use user.multiscale.v1 as the next Android slice, preserving daily watchlist and separating missing from ready EMA values|user;spec.terminal TIM-03,R02,AT-04|repository/android
accept.multiscale:Packaged Android app shows nine intervals and 45 ready EMA values in demo; ISS results match independently sampled history, warmup remains absent, late responses cannot mix tickers or sources, gestures and restored selection work|android.multiscale;TESTS/README.md|repository/android
android.assistant:Decision support with exactly five anchored bottom actions, muted themes, appearance switch and functional skeletons. Follow the supplied screen composition closely: compact instrument strip, timeframe selector above chart, collapsible scenarios, event feed and grouped settings|user correction 2026-12-15;spec.terminal GEN-04,ARC-03,UI-03,UI-06|repository/android
android.continue:Continue Android autonomously; chosen increment is consistent timeframe and candle identity across chart, scenarios, events and calendar|research-material/user-request-android-continue-2026-12-15.txt;android.assistant;android.multiscale|repository/android
accept.linked:Show the selected instrument's own reviewed series for all supported timeframes. Drill into the matching candle even for multiple bars on one date. Reject stale or missing confirmation, preserve feed scope on return and label daily multi-instrument results|android.continue;spec.terminal UI-03,UI-06|repository/android
accept.assistant:Overview, chart, scenarios, events and more work with the same instrument and source. Conditions link to actual history, pending and stale results do not masquerade as fresh analysis, themes survive restart and all five actions remain accessible|android.assistant;TESTS/README.md|repository/android
android.watchlist:Search instruments and add them to personal lists; use the three supplied wireframes for list management, editing and search|research-material/user-request-watchlist-2026-12-15.txt;user 1000155900.jpg,1000155901.jpg,1000155902.jpg|repository/android
accept.watchlist:Search stocks and futures by ticker or name and stocks by ISIN; batch-add to a chosen list without duplicates, edit membership, name and order, persist lists and display only the active one across linked screens|android.watchlist;TESTS/README.md|repository/android
architecture:Preserve Graph + Event Bus + Template / Instance with shared Rust core and hexagonal boundaries|user;spec.terminal|architecture
providers:Provide configurable adapters for Finam Trade API and MOEX ISS; retain TradingView as a conditional integration with explicit capabilities|user 2026-12-14|data/providers
tradingview:No specific TradingView API or data contract has been selected; do not assume one exists for persistent ingestion|user clarification 2026-12-14|data/providers/tradingview
recovery:After complete process shutdown and reopening a day later, restore state, fetch missing available data, recompute dependent analytics, and report actual freshness|user 2026-12-14|runtime/recovery
updates:Design application updates from GitHub Releases with platform compatibility and recoverable state migration|user 2026-12-14|distribution/updates
delivery:Upload the updated specification, repository rules, folder structure, and workflow rules from another user repository into Terminal|user 2026-12-14|repository
preserve:Preserve the existing Android application and its build entrypoint during foundation setup|delivery scope|repository/android
spec.terminal:docs/Trading_Terminal_Specification.md|specification 0.6|*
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
