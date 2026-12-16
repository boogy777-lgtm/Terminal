"""Architectural guard for ARC-05, HEX-04, DEP-01, LIB-02, AT-33 and AT-77.

Run `python TESTS/contracts/core_boundary.py`. Inspect resolved package IDs,
including feature-gated, build and foreign-target edges. Never infer a crate's
identity from an import spelling or a dependency alias.
"""
import hashlib
import json
import os
import subprocess
from collections import deque
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CORE = {"domain", "application"}
PORTABLE = CORE | {"config", "graph", "analytics", "ema-spread", "data", "input", "research", "runtime", "protocol", "update"}
# Allowed *direct* local dependencies. An adapter may implement a port, but
# only an executable composition root is allowed to wire concrete adapters.
ALLOWED = {
    "domain": set(),
    "application": {"domain"},
    "graph": CORE,
    "config": CORE | {"graph", "input"},
    "analytics": CORE | {"graph"},
    "ema-spread": CORE | {"analytics", "graph"},
    "research": CORE | {"analytics", "graph"},
    "data": CORE,
    "input": set(),
    "protocol": CORE,
    "runtime": PORTABLE - {"update", "runtime"},
    "update": CORE,
    "storage": CORE,
    "chart": {"domain", "input"},
    "ffi": CORE | {"protocol", "runtime", "chart"},
    "provider-moex": CORE | {"data"},
    "provider-finam": CORE | {"data"},
    "provider-tradingview": CORE | {"data", "input"},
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
    "proc-macro2", "quote", "syn", "unicode-ident", "ryu",
    "ferrochart-core", "ferrochart-indicators", "smallvec",
}
FERROCHART_VERSION = "0.8.0"
SMOOTH_SHA256 = "4c3704800e4ad6ebb202d41f38b714d39783cc6b3708acaa725bf19aed6ec3b7"
FERROCHART_PACKAGES = ("ferrochart-core", "ferrochart-indicators")
# FerroChart 0.8.0's renderer and text stack also contain non-obvious names.
RENDER_FONT_PACKAGES = {
    "ferrochart-text", "ab_glyph", "ab_glyph_rasterizer", "owned_ttf_parser",
    "ttf-parser", "tiny-skia", "tiny-skia-path",
}
SIGNATURE_LIBRARIES = {
    "block-buffer", "cfg-if", "const-oid", "cpufeatures", "crypto-common",
    "curve25519-dalek", "curve25519-dalek-derive", "digest", "ed25519",
    "ed25519-dalek", "fiat-crypto", "generic-array", "hex", "hybrid-array",
    "libc", "rustc_version", "semver", "sha2", "signature",
    "subtle", "thiserror", "thiserror-impl", "typenum", "version_check", "zeroize",
}


def graph(manifest, *, locked=True):
    args = ["cargo", "metadata", "--format-version", "1", "--all-features", "--offline",
            "--manifest-path", str(manifest)]
    if locked:
        args.append("--locked")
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


def ferrochart_profile_violations(metadata):
    """Audit resolved versions, analytics declarations and the daemon closure."""
    resolve = metadata["resolve"]
    if resolve is None:
        yield "FerroChart profile requires resolved Cargo metadata"
        return
    nodes = {node["id"]: node for node in resolve["nodes"]}
    packages = [pkg for pkg in metadata["packages"] if pkg["id"] in nodes]
    analytics = [pkg for pkg in packages if pkg["name"] == "terminal-analytics"]
    if len(analytics) != 1:
        yield f"FerroChart profile: expected exactly one resolved terminal-analytics, found {len(analytics)}"

    for package in packages:
        if package["name"] == "yata":
            yield f"FerroChart profile: forbidden Yata package {package['id']}"

    for name in FERROCHART_PACKAGES:
        matching = [pkg for pkg in packages if pkg["name"] == name]
        if len(matching) != 1 or matching[0]["version"] != FERROCHART_VERSION:
            resolved = ", ".join(sorted(f"{pkg['version']} ({pkg['id']})" for pkg in matching)) or "none"
            yield f"FerroChart profile: expected exactly one {name} {FERROCHART_VERSION}; found {resolved}"
        if len(analytics) != 1:
            continue
        declarations = [dep for dep in analytics[0]["dependencies"]
                        if dep["name"] == name and dep["kind"] is None]
        if (not any(dep["target"] is None for dep in declarations)
                or any(dep["req"] != f"={FERROCHART_VERSION}" for dep in declarations)):
            yield f"FerroChart profile: terminal-analytics must declare an unconditional normal {name} dependency pinned to ={FERROCHART_VERSION}"
        if name == "ferrochart-core" and any(dep["uses_default_features"] for dep in declarations):
            yield "FerroChart profile: terminal-analytics must disable ferrochart-core default features"
        ids = {pkg["id"] for pkg in matching}
        if not any(dep["pkg"] in ids and any(kind["kind"] is None and kind["target"] is None
                                              for kind in dep["dep_kinds"])
                   for dep in nodes[analytics[0]["id"]]["deps"]):
            yield f"FerroChart profile: terminal-analytics must resolve a normal direct dependency on {name}"

    if any(pkg["name"] == "terminal-daemon" for pkg in packages):
        for name, version in sorted(production_closure(Path(metadata["workspace_root"]), "terminal-daemon")):
            if (name.startswith("ferrochart-render") or "font" in name.lower()
                    or name in RENDER_FONT_PACKAGES):
                yield f"FerroChart profile: daemon production closure contains render/font package {name} {version}"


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
        *ferrochart_profile_violations(metadata),
        *unregistered_manifests(ROOT, metadata),
    ]
    # Private upstream kernel.rs:149-221. Keep the stream on the same
    # implementation as the public batch API, including during upgrades.
    smooth = ROOT / "crates/terminal-application/src/vendor/ferrochart_smooth.rs"
    if FERROCHART_VERSION != "0.8.0" or hashlib.sha256(smooth.read_bytes()).hexdigest() != SMOOTH_SHA256:
        issues.append("FerroChart Smooth source does not match the audited 0.8.0 extract")
    members = {p["name"] for p in metadata["packages"] if p["id"] in metadata["workspace_members"]}
    for role in CORE:
        if f"terminal-{role}" not in members:
            issues.append(f"required core package missing: terminal-{role}")
    if issues:
        raise SystemExit("\n".join(sorted(set(issues))))
    print(f"Architecture OK: {len(metadata['workspace_members'])} packages, "
          "normal + build dependencies, all targets and features; "
          f"FerroChart {FERROCHART_VERSION}")


if __name__ == "__main__":
    main()
