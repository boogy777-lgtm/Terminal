"""Opt-in: after cargo fetch --locked and cargo metadata --all-features, run
python TESTS/contracts/tradingview_source.py. All Cargo queries below are offline.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tomllib

from core_boundary import ROOT, dependencies

NAME, VERSION = "tradingview-rs", "0.4.5"
SHA256 = "9cdcf9b415ec561d561a11dfcc47b89f5e0f27e6ed85db3f97a905e2dbfbbec2"
SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
PROVIDER = "terminal-provider-tradingview"
TARGETS = ("all", "aarch64-linux-android", "armv7-linux-androideabi", "x86_64-linux-android")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def cargo(*args):
    return subprocess.check_output(
        ["cargo", *args], cwd=ROOT, encoding="utf-8")


def tree(package, target, enabled=False):
    args = ["tree", "--locked", "--offline", "--color", "never", "-p", package,
            "--target", target, "--edges", "normal,build", "--prefix", "none",
            "--format", "{p}|{f}"]
    if enabled:
        args += ["--features", "vnquants"]
    result = {}
    for line in cargo(*args).splitlines():
        identity, features = line.removesuffix(" (*)").split("|", 1)
        name, version, *_ = identity.split()
        require(version.startswith("v"), "Unrecognized cargo tree output")
        result.setdefault(identity, set()).update(f.strip() for f in features.split(",") if f.strip())
    require(any(key.split()[0] == package for key in result), f"Missing tree root: {package}")
    return result


def main():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    locked = [p for p in lock["package"] if p["name"] == NAME]
    require(len(locked) == 1 and locked[0]["version"] == VERSION
            and locked[0].get("source") == SOURCE and locked[0].get("checksum") == SHA256,
            "Cargo.lock must pin the audited crates.io SDK release and checksum")

    metadata = json.loads(cargo("metadata", "--locked", "--offline", "--all-features",
                                "--format-version", "1"))
    members = [p for p in metadata["packages"] if p["id"] in metadata["workspace_members"]]
    sdk = [p for p in metadata["packages"] if p["name"] == NAME]
    require(len(sdk) == 1 and sdk[0]["version"] == VERSION and sdk[0]["source"] == SOURCE,
            "Metadata must resolve exactly the audited crates.io SDK")
    provider = [p for p in members if p["name"] == PROVIDER]
    require(len(provider) == 1, "Missing or duplicate TradingView provider")
    provider = provider[0]
    declared = [(p["name"], d) for p in members for d in p["dependencies"] if d["name"] == NAME]
    require(len(declared) == 1 and declared[0][0] == PROVIDER,
            "Only the TradingView provider may declare the SDK")
    dep = declared[0][1]
    require(dep["rename"] == "tv-vnquants" and dep["req"] == "=0.4.5"
            and dep["optional"] and not dep["uses_default_features"]
            and dep["kind"] is None and dep["target"] is None,
            "SDK must be an exact, optional normal tv-vnquants dependency without defaults")
    features = provider["features"]
    require(features.get("vnquants") == ["dep:tv-vnquants"] and all(
        not any(item == "vnquants" or item == "dep:tv-vnquants"
                or item.startswith(("tv-vnquants/", "tv-vnquants?/"))
                for item in values)
        for key, values in features.items() if key != "vnquants"),
        "Only provider feature vnquants may activate the SDK")
    require(sdk[0]["id"] in dict(dependencies(metadata)).get(provider["id"], {}),
            "Provider does not resolve to the audited SDK")

    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    if not home.is_absolute():
        home = ROOT / home
    archives = (home / "registry" / "cache").glob(f"*/{NAME}-{VERSION}.crate")
    archive = next((p for p in archives if hashlib.sha256(p.read_bytes()).hexdigest() == SHA256), None)
    require(archive is not None, "Audited SDK archive missing from CARGO_HOME registry cache")
    source = Path(sdk[0]["manifest_path"]).parent
    with tarfile.open(archive, "r:gz") as tar:
        prefix = f"{NAME}-{VERSION}/"
        selected = {}
        for member in tar:
            path = member.name.removeprefix(prefix)
            if member.name.startswith(prefix) and (path.endswith((".rs", ".toml"))
                                                     or path == ".cargo_vcs_info.json"):
                require(member.isfile() and path not in selected and ".." not in Path(path).parts,
                        "Unexpected SDK archive entry")
                selected[path] = tar.extractfile(member).read()
    vcs = json.loads(selected.get(".cargo_vcs_info.json", b"{}"))
    require(vcs.get("git", {}).get("sha1") == "1e2568c044a5d6ffb561bb9fba2ef6371b39b913"
            and vcs.get("path_in_vcs") == "crates/tradingview", "Unexpected SDK VCS provenance")
    local = {p.relative_to(source).as_posix() for p in source.rglob("*")
             if p.is_file() and (p.suffix in {".rs", ".toml"} or p.name == ".cargo_vcs_info.json")}
    require(local == selected.keys() and all((source / name).read_bytes() == data
                                             for name, data in selected.items()),
            "Resolved SDK sources or manifests differ from the audited archive")

    default_provider = None
    for target in TARGETS:
        for package in (PROVIDER, "terminal-daemon", "terminal-ffi"):
            closure = tree(package, target)
            require(not any(key.split()[0] == NAME for key in closure),
                    f"SDK unexpectedly enabled for {package} on {target}")
            if package == PROVIDER and target == "all":
                default_provider = closure
        enabled = tree(PROVIDER, target, enabled=True)
        sdk_features = [features for key, features in enabled.items() if key.split()[0] == NAME]
        require(len(sdk_features) == 1 and not sdk_features[0] & {"user", "rustls-tls"},
                f"SDK missing or forbidden features enabled on {target}")
        if target == "all":
            added, removed = enabled.keys() - default_provider.keys(), default_provider.keys() - enabled.keys()
    print(f"SDK provenance and scoped features OK; all-target production package cost: "
          f"+{len(added)} -{len(removed)} (net {len(added) - len(removed):+d})")


if __name__ == "__main__":
    main()
