"""Architectural guard for ARC-05, HEX-04, DEP-01, LIB-02, AT-33 and AT-77.

Run `python TESTS/contracts/core_boundary.py`. Inspect resolved package IDs,
including feature-gated, build and foreign-target edges. Never infer a crate's
identity from an import spelling or a dependency alias.
"""
import json
import os
import subprocess
from collections import deque
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CORE = {"domain", "application"}
PORTABLE = CORE | {"config", "graph", "analytics", "data", "research", "runtime", "protocol", "update"}
# Allowed *direct* local dependencies. An adapter may implement a port, but
# only an executable composition root is allowed to wire concrete adapters.
ALLOWED = {
    "domain": set(),
    "application": {"domain"},
    "graph": CORE,
    "config": CORE | {"graph"},
    "analytics": CORE | {"graph"},
    "research": CORE | {"analytics", "graph"},
    "data": CORE,
    "protocol": CORE,
    "runtime": PORTABLE - {"update", "runtime"},
    "update": CORE,
    "storage": CORE,
    "ffi": CORE | {"protocol", "runtime"},
    "provider-moex": CORE | {"data"},
    "provider-finam": CORE | {"data"},
    "provider-tradingview": CORE | {"data"},
    "archive-yandex": CORE,
    "update-github": {"update"},
    "runtime-api": CORE | {"protocol", "runtime"},
    "daemon": set(),
}
ALLOWED["daemon"] = ALLOWED.keys() - {"ffi", "daemon"}
LOCATIONS = {
    "daemon": "apps/daemon",
    "archive-yandex": "adapters/archive/yandex-disk",
    "provider-moex": "adapters/providers/moex",
    "provider-finam": "adapters/providers/finam",
    "provider-tradingview": "adapters/providers/tradingview",
    "update-github": "adapters/updates/github",
    "runtime-api": "adapters/runtime-api",
}
# The current portable numerical, orchestration and codec closure is audited.
# A new third-party crate here requires a deliberate review, even via a helper.
PORTABLE_LIBRARIES = {
    "serde", "serde_core", "serde_json", "serde_derive", "itoa", "memchr", "zmij",
    "proc-macro2", "quote", "syn", "unicode-ident", "ryu", "yata",
}
YATA_VERSION = "0.7.0"
YATA_FEATURES = frozenset({"period_type_u32"})
SIGNATURE_LIBRARIES = {
    "block-buffer", "cfg-if", "const-oid", "cpufeatures", "crypto-common",
    "curve25519-dalek", "curve25519-dalek-derive", "digest", "ed25519",
    "ed25519-dalek", "fiat-crypto", "generic-array", "hex", "hybrid-array",
    "libc", "rustc_version", "semver", "sha2", "signature",
    "subtle", "thiserror", "thiserror-impl", "typenum", "version_check", "zeroize",
}


def graph(manifest, *, locked=True):
    args = ["cargo", "metadata", "--format-version", "1", "--all-features",
            "--manifest-path", str(manifest)]
    if locked:
        args.append("--locked")
    else:
        args.append("--offline")  # isolated, dependency-free negative fixtures
    return json.loads(subprocess.check_output(args, cwd=manifest.parent))


def dependencies(metadata):
    for node in metadata["resolve"]["nodes"]:
        links = {}
        for dep in node["deps"]:
            for kind in dep["dep_kinds"]:
                if kind["kind"] == "dev":
                    continue
                label = kind["kind"] or "normal"
                if kind.get("target"):
                    label += ":" + kind["target"]
                links.setdefault(dep["pkg"], label)
        yield node["id"], links


def yata_profile_violations(metadata):
    """Audit the unified Yata profile of one resolved Cargo graph."""
    resolve = metadata["resolve"]
    if resolve is None:
        yield "Yata profile requires resolved Cargo metadata"
        return
    nodes = {node["id"]: node for node in resolve["nodes"]}
    packages = [pkg for pkg in metadata["packages"] if pkg["id"] in nodes]
    analytics = [pkg for pkg in packages if pkg["name"] == "terminal-analytics"]
    if len(analytics) != 1:
        yield f"Yata profile: expected exactly one resolved terminal-analytics, found {len(analytics)}"

    yata = [pkg for pkg in packages if pkg["name"] == "yata"]
    if len(yata) != 1:
        resolved = ", ".join(sorted(f"yata {pkg['version']} ({pkg['id']})" for pkg in yata)) or "none"
        yield f"Yata profile: expected exactly one resolved Yata package; found {resolved}"
        return

    package = yata[0]
    package_id = package["id"]
    if package["version"] != YATA_VERSION:
        yield f"Yata profile: expected Yata version {YATA_VERSION}; found {package['version']} ({package_id})"
    features = set(nodes[package_id]["features"])
    if features != YATA_FEATURES:
        yield f"Yata profile: expected Yata features {sorted(YATA_FEATURES)}; found {sorted(features)}"
    if len(analytics) == 1 and not any(
        dep["pkg"] == package_id and any(kind["kind"] is None for kind in dep["dep_kinds"])
        for dep in nodes[analytics[0]["id"]]["deps"]
    ):
        yield "Yata profile: terminal-analytics must have a normal dependency on the resolved Yata package"


def production_closure(root, package):
    """Resolve this package alone, without features activated by a sibling's dependencies."""
    output = subprocess.check_output(
        ["cargo", "tree", "--locked", "--offline", "--color", "never", "-p", package,
         "--target", "all", "--all-features", "--edges", "normal,build",
         "--prefix", "none", "--format", "{p}"], cwd=root, encoding="utf-8")
    closure = set()
    for line in output.splitlines():
        name, version, *_ = line.split()
        if not version.startswith("v"):
            raise ValueError(f"unrecognized cargo tree package: {line}")
        closure.add((name, version[1:]))
    if not any(name == package for name, _ in closure):
        raise ValueError(f"cargo tree omitted its root: {package}")
    return closure


def violations(metadata):
    root = Path(metadata["workspace_root"])
    packages = {p["id"]: p for p in metadata["packages"]}
    edges = dict(dependencies(metadata))
    roles = {}
    for key in metadata["workspace_members"]:
        pkg = packages[key]
        role = pkg["name"].removeprefix("terminal-")
        if role not in ALLOWED or pkg["name"] != "terminal-" + role:
            yield f"unclassified workspace package {pkg['name']}: {pkg['manifest_path']}"
            continue
        expected = root / LOCATIONS.get(role, "crates/" + pkg["name"]) / "Cargo.toml"
        if expected.resolve() != Path(pkg["manifest_path"]).resolve():
            yield f"wrong location for {pkg['name']}: expected {expected}"
        if role in CORE:
            for target in pkg["targets"]:
                kinds = set(target["kind"])
                if kinds & {"test", "example", "bench"}:
                    continue
                source = Path(target["src_path"]).resolve()
                if kinds != {"lib"} or not source.is_relative_to(expected.parent / "src"):
                    yield f"unguarded core target: {pkg['name']} {sorted(kinds)} at {source}"
        roles[key] = role

    for key, role in sorted(roles.items()):
        closure = None
        libraries = PORTABLE_LIBRARIES | (SIGNATURE_LIBRARIES if role == "update" else set())
        if role in CORE:
            libraries = set()
        queue = deque([(key, packages[key]["name"])])
        seen = {key}
        while queue:
            parent, route = queue.popleft()
            for child, label in edges[parent].items():
                pkg = packages[child]
                name = pkg["name"]
                path = f"{route} -[{label}]-> {name}"
                if parent == key and child in roles and roles[child] not in ALLOWED[role]:
                    yield f"forbidden direction: {path}"
                if child in seen:
                    continue
                seen.add(child)
                if child not in roles:
                    if pkg["source"] is None or name.startswith("terminal-"):
                        yield f"unclassified path dependency: {path}"
                    if role in PORTABLE and name not in libraries:
                        # Metadata unifies optional dependencies across unrelated
                        # workspace members. Confirm transitive findings with the
                        # package's own all-feature tree. Core stays std-only.
                        if role in CORE or parent == key:
                            yield f"non-portable dependency: {path}"
                        else:
                            if closure is None:
                                closure = production_closure(root, packages[key]["name"])
                            if (name, pkg["version"]) in closure:
                                yield f"non-portable dependency: {path}"
                elif role in PORTABLE and roles[child] not in PORTABLE:
                    yield f"concrete adapter in portable layer: {path}"
                queue.append((child, path))


def manifests(root):
    for source in ("crates", "apps", "adapters"):
        for directory, children, files in os.walk(root / source):
            children[:] = [d for d in children if d not in
                           {"target", "node_modules", ".git", ".gradle", ".kotlin"}]
            if "Cargo.toml" in files:
                yield Path(directory) / "Cargo.toml"


def unregistered_manifests(root, metadata):
    registered = {Path(p["manifest_path"]).resolve() for p in metadata["packages"]
                  if p["id"] in metadata["workspace_members"]}
    # Desktop resolves GPUI separately so Android builds need no GUI toolchain.
    # Its local dependencies must still resolve to the guarded workspace.
    for manifest in manifests(root):
        if manifest != root / "apps/desktop/Cargo.toml":
            if manifest.resolve() not in registered:
                yield f"Cargo manifest outside the architecture graph: {manifest.relative_to(root)}"
            continue
        desktop = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1",
             "--manifest-path", str(manifest)], cwd=manifest.parent))
        for package in desktop["packages"]:
            if Path(package["manifest_path"]).resolve() != manifest.resolve():
                yield f"unclassified desktop workspace member: {package['name']}"
            for dep in package["dependencies"]:
                if dep["kind"] == "dev":
                    continue
                if "path" in dep and (Path(dep["path"]) / "Cargo.toml").resolve() not in registered:
                    yield f"desktop depends on unguarded path: {dep['name']}"
                if dep["name"].startswith("terminal-") and (
                    "path" not in dep or dep["name"] in {"terminal-ffi", "terminal-daemon"}
                ):
                    yield f"desktop must use Rust application ports: {dep['name']}"


def main():
    metadata = graph(ROOT / "Cargo.toml")
    issues = [
        *violations(metadata),
        *yata_profile_violations(metadata),
        *unregistered_manifests(ROOT, metadata),
    ]
    members = {p["name"] for p in metadata["packages"] if p["id"] in metadata["workspace_members"]}
    for role in CORE:
        if f"terminal-{role}" not in members:
            issues.append(f"required core package missing: terminal-{role}")
    if issues:
        raise SystemExit("\n".join(sorted(set(issues))))
    print(f"Architecture OK: {len(metadata['workspace_members'])} packages, "
          "normal + build dependencies, all targets and features; "
          f"Yata {YATA_VERSION}/{','.join(sorted(YATA_FEATURES))}")


if __name__ == "__main__":
    main()
