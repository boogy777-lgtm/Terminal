product:Develop Trading Intelligence Terminal according to the registered specification; current repository contains an Android bootstrap only|user;spec.terminal|product
architecture:Preserve Graph + Event Bus + Template / Instance with shared Rust core and hexagonal boundaries|user;spec.terminal|architecture
providers:Provide configurable adapters for Finam Trade API and MOEX ISS; retain TradingView as a conditional integration with explicit capabilities|user 2026-12-14|data/providers
tradingview:No specific TradingView API or data contract has been selected; do not assume one exists for persistent ingestion|user clarification 2026-12-14|data/providers/tradingview
recovery:After complete process shutdown and reopening a day later, restore state, fetch missing available data, recompute dependent analytics, and report actual freshness|user 2026-12-14|runtime/recovery
updates:Design application updates from GitHub Releases with platform compatibility and recoverable state migration|user 2026-12-14|distribution/updates
delivery:Upload the updated specification, repository rules, folder structure, and workflow rules from another user repository into Terminal|user 2026-12-14|repository
preserve:Preserve the existing Android application and its build entrypoint during foundation setup|delivery scope|repository/android
spec.terminal:docs/Trading_Terminal_Specification.md|specification 0.4|*
spec.repository:docs/REPOSITORY_RULES.md|project rules|*
spec.distribution:docs/DISTRIBUTION.md|release and updater boundary|distribution
spec.roadmap:docs/ROADMAP.md|implementation milestones|product
spec.contracts:docs/CONTRACTS.md|contract routing|architecture
spec.acceptance:docs/ACCEPTANCE.md|acceptance routing|product
spec.validation:docs/VALIDATION.md|foundation verification evidence|repository
accept.foundation:Remote Terminal contains the reviewed foundation; checks and remaining implementation work are reported distinctly|user delivery scope|repository
