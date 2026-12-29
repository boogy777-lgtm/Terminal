#!/usr/bin/env python3
"""RND-006, round 31. Read-only source audit. Linux, Python 3.12.16, Git 2.56.1.
Usage: python3 verify-sdk.py FORK_REPO UPSTREAM_REPO. No checkout or network.
"""
import json
import re
import shlex
import subprocess
import sys

FORK = "e20d9f790649f0e5068ab71e74aa722a671aa266"
RND1 = "9de018c185a27e31bad5def2b023323004baf166"
RND2 = "e449edbf8b9047f552307171e2871d4bc30c708a"
HEAD = "8dbc50b4d2e98a7198d3e7bc01b8a3a04f551443"
SDK = "packages/addon-sdk/src/"
ADDON = "apps/frontend/src/addons/"
SQL = "crates/storage-sqlite/src/market_data/repository.rs"


def git(sha, *args):
    repo = sys.argv[1] if sha == FORK else sys.argv[2]
    cmd = ["git", "--no-lazy-fetch", "--no-replace-objects", "-C", repo, *args]
    return subprocess.check_output(cmd).decode()


def tree(sha):
    rows = git(sha, "ls-tree", "-rz", sha).rstrip("\0").split("\0")
    return {path: meta for meta, path in (row.split("\t", 1) for row in rows)}


def check(label, actual, expected):
    if actual != expected:
        raise ValueError(f"{label}: expected {expected!r}, got {actual!r}")


def section(source, start, end):
    pos = source.index(start)
    return source[pos:source.index(end, pos) + len(end)]


def inspect(sha, baseline):
    def read(path):
        return git(sha, "cat-file", "blob", f"{sha}:{path}")

    version = json.loads(read("packages/addon-sdk/package.json"))["version"]
    newer = sha in (RND2, HEAD)
    check("SDK", version, "3.14.0" if sha == FORK else "3.14.1")
    check("host", f'version = "{version}"' in read("Cargo.toml").splitlines(), True)
    manifest = read(SDK + "manifest.ts")
    perms = read(SDK + "permissions.ts")
    types = read(SDK + "data-types.ts")
    host = read(SDK + "host-api.ts")
    bridge = read(ADDON + "type-bridge.ts")
    manager = read(ADDON + "iframe/addon-iframe-manager.ts")
    sandbox = read(ADDON + "iframe/addon-sandbox-entry.tsx")
    sql = read(SQL)

    def methods(kind):
        block = section(manager, f"const ALLOWED_{kind}_METHODS = new Set([", "]);")
        return set(re.findall(r'"([\w.]+)"', block))

    api, events = methods("API"), methods("EVENT")
    check("iframe API/events", (len(api), len(events)), (103 if sha == FORK else 104, 8))
    check("network.getApprovedHosts", "network.getApprovedHosts" in api, sha != FORK)
    check("includeArchived", "getAll(includeArchived?: boolean): Promise<Account[]>;" in host, newer)
    check("accounts bridge", "internalAPI.getAccounts(includeArchived)" in bridge, newer)
    check("privacy", ("balanceHidden: readBalanceHidden()" in manager,
                      '"privacyUpdate"' in manager, '"privacyUpdate"' in sandbox), (newer,) * 3)
    check("settings projection", "withoutAccountOrder" in bridge, sha != FORK)
    dividend = section(host, "export interface DividendEvent {", "\n}")
    check("DividendEvent.currency", "currency?: string;" in dividend, sha != FORK)
    check("D1", "getHistory(assetId: string): Promise<Quote[]>;" in host, True)
    check("D1 bridge", "getHistory: internalAPI.getQuoteHistory" in bridge, True)
    check("runtime protocol", "ADDON_SANDBOX_RUNTIME_PROTOCOL_VERSION = 1;" in
          read(ADDON + "iframe/addon-sandbox-assets.ts"), True)
    check("mobile", "pinnedAddonItems.slice(0, 1)" in
          read("apps/frontend/src/pages/layouts/navigation/mobile-navbar.tsx"), True)

    for category, prefix in [("quotes", "quotes."), ("market-data", "market."),
                             ("settings", "settings.")]:
        block = section(perms, f"id: '{category}',", "riskLevel:")
        grants = re.findall(r"'(\w+)'", block.split("functions:")[1])
        check(category, {m for m in api if m.startswith(prefix)}, {prefix + g for g in grants})
    implicit = section(perms, "const BASELINE_PERMISSION_CATEGORIES = [", "] as const")
    check("baseline", re.findall(r"'(\w+)'", implicit), ["ui", "query", "toast", "logger", "storage"])
    check("storage", {m for m in api if m.startswith("storage.")},
          {"storage.get", "storage.set", "storage.delete"})
    check("market events", {e for e in events if e.startswith("events.market.")},
          {"events.market.onSyncStart", "events.market.onSyncComplete"})

    # Compare complete relevant declarations, not just package versions.
    fragments = {
        "manifest": manifest, "permissions": perms, "event allowlist": events,
        "API except network.getApprovedHosts": api - {"network.getApprovedHosts"},
        "D1 SQL": section(sql, "    fn get_historical_quotes(", "\n    }"),
        "source priority": section(sql, "const SOURCE_PRIORITY_CASE_Q:", ";"),
    }
    for name in ("Quote", "Settings"):
        fragments[name] = section(types, f"export interface {name} {{", "\n}")
    for name in ("QuotesAPI", "MarketDataAPI", "StorageAPI", "NavigationAPI"):
        fragments[name] = section(host, f"export interface {name} {{", "\n}")
    for key, value in fragments.items():
        check(key, value, baseline.setdefault(key, value))
    print(f"{sha[:7]} SDK {version} API {len(api)} events {len(events)} archived/privacy {newer}")


def audit():
    refs = (FORK, RND1, RND2, HEAD)
    trees = {sha: tree(sha) for sha in refs}
    baseline = {}
    for sha in refs:
        try:
            inspect(sha, baseline)
        except (ValueError, IndexError) as error:
            raise ValueError(f"{sha}: {error}") from error
    for a, b, count in [(FORK, RND1, 871), (RND1, RND2, 15), (RND2, HEAD, 9),
                        (RND1, HEAD, 24), (FORK, HEAD, 876)]:
        before, after = trees[a], trees[b]
        changed = {p for p in before.keys() | after.keys() if before.get(p) != after.get(p)}
        label = f"{a[:7]}..{b[:7]}"
        check(label, len(changed), count)
        if a == RND2:
            check("outside activity", sorted(p for p in changed if not
                  p.startswith("apps/frontend/src/pages/activity/")), [])
        if a == RND1:
            check("SDK delta", sorted(p for p in changed if p.startswith(SDK)), [SDK + "host-api.ts"])
        print(f"{label} changed paths {len(changed)}")
    for path in (ADDON + "contribution-registry.ts", ADDON + "addons-core.ts",
                 "apps/frontend/addon-sandbox.html", "crates/core/src/addons/service.rs",
                 "crates/core/src/addons/models.rs", "crates/storage-sqlite/src/addons/storage.rs",
                 "crates/storage-sqlite/migrations/2026-07-08-000001_addon_storage/up.sql"):
        check(path, len({trees[s][path] for s in refs}), 1)
    print("PASS source only")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    try:
        audit()
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"{__file__}: expected four pinned Git trees matching RND-006, got {error}\n"
                 f"repro: {shlex.join([sys.executable, *sys.argv])}")
