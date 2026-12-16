#!/usr/bin/env python3
"""Offline TradingView 0.4.1 vs quote_replay proof. Run from repository root.

Requires Python with tarfile's data filter, the published crate in CARGO_HOME,
its locked dependencies cached, and an existing release quote_replay binary.
--stage TARGET/NEW-DIRECTORY only prepares a persistent crate for separate checks.
"""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tarfile
import tempfile

REPO = Path(__file__).resolve().parents[2]
TARGET = REPO / "target"
NAME = "tradingview-0.4.1"
CHECKSUM = "c51a456ea3773bee50b5db1b4b5c1aa688a388053ba3755ade0e916422f63409"
VCS = "19dcd323bf0166913eb6fccfc5a294f2e50be53b"
FILTER = "terminal_probe::"
VALUES = ({"lp": 100}, {"ch": 0.25}, {"lp": 101}, {"ch": 0.5}, {"lp": 102})
PACKETS = [
    {"m": "qsd", "p": ["qs_demo", {"n": "MOEX:SBER", "s": "ok", "v": values}]}
    for values in VALUES
]


def archive_bytes():
    cargo_home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    candidates = sorted((cargo_home / "registry" / "cache").glob(f"*/{NAME}.crate"))
    for path in candidates:
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() == CHECKSUM:
            return data
    raise RuntimeError(f"no checksum-matching {NAME}.crate in {cargo_home / 'registry' / 'cache'}")


def stage(root: Path) -> Path:
    """Create a new staging directory under target and return its crate path."""
    target = TARGET.resolve()
    root = root.resolve()
    if root == target or not root.is_relative_to(target):
        raise ValueError("stage directory must be a new subdirectory of target")
    data = archive_bytes()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        members = archive.getmembers()
        seen = set()
        for member in members:
            name = member.name.rstrip("/")
            parts = PurePosixPath(name).parts
            if (
                not parts
                or parts[0] != NAME
                or name.startswith("/")
                or "\\" in name
                or ":" in name
                or any(
                    part in ("", ".", "..") or part.endswith((" ", "."))
                    for part in name.split("/")
                )
                or not (member.isfile() or member.isdir())
                or name.casefold() in seen
            ):
                raise ValueError(f"unsafe or duplicate archive member: {member.name!r}")
            seen.add(name.casefold())
        vcs_file = archive.extractfile(f"{NAME}/.cargo_vcs_info.json")
        if vcs_file is None:
            raise ValueError("missing VCS metadata")
        vcs = json.load(vcs_file)
        if vcs.get("git", {}).get("sha1") != VCS or vcs.get("path_in_vcs") != "":
            raise ValueError("VCS metadata mismatch")
        if f"{NAME}/Cargo.lock".casefold() not in seen:
            raise ValueError("published Cargo.lock is missing")
        root.mkdir(parents=False, exist_ok=False)
        archive.extractall(root, members=members, filter="data")

    crate = root / NAME
    manifest = crate / "Cargo.toml"
    lib = crate / "src" / "lib.rs"
    original_manifest = manifest.read_bytes()
    original_lib = lib.read_bytes()
    if b"\n[workspace]" in original_manifest:
        raise ValueError("unexpected workspace in published manifest")
    module = Path(__file__).with_name("tradingview_drager.rs").read_bytes()
    with (crate / "src" / "terminal_probe.json").open("xb") as fixture:
        fixture.write(json.dumps(PACKETS, separators=(",", ":")).encode("utf-8"))
    with manifest.open("ab") as output:
        output.write(b"\n[workspace]\n")
    with lib.open("ab") as output:
        output.write(b"\n" + module)
    if manifest.read_bytes() != original_manifest + b"\n[workspace]\n":
        raise RuntimeError("manifest is not an append-only modification")
    if lib.read_bytes() != original_lib + b"\n" + module:
        raise RuntimeError("lib.rs is not an append-only modification")
    print(f"staged crate: {crate}", flush=True)
    print(f"test filter: {FILTER}", flush=True)
    return crate


def run(crate: Path):
    executable = TARGET / "release" / "examples" / (
        "quote_replay.exe" if os.name == "nt" else "quote_replay"
    )
    if not executable.is_file():
        raise FileNotFoundError(f"release replay executable not found: {executable}")
    subprocess.run(
        [
            "cargo", "test", "--offline", "--locked", "--manifest-path",
            str(crate / "Cargo.toml"), "--target-dir", str(crate.parent / "cargo-target"),
            "--lib", FILTER, "--", "--nocapture",
        ],
        cwd=REPO,
        check=True,
    )
    frames = []
    expected_prices = (100, 100, 101, 101, 102)
    expected_changes = (None, 0.25, 0.25, 0.5, 0.5)
    for index, packet in enumerate(PACKETS):
        payload = json.dumps(packet, separators=(",", ":"), ensure_ascii=False)
        length = len(payload.encode("utf-16-le")) // 2
        frames.append(f"~m~{length}~m~{payload}")
        result = subprocess.run(
            [str(executable), "qs_demo", "MOEX:SBER"],
            input="\n".join(frames) + "\n",
            text=True,
            capture_output=True,
            cwd=REPO,
            check=True,
        )
        actual = json.loads(result.stdout)
        expected = {
            "updates": index + 1,
            "close": expected_prices[index],
            "change": expected_changes[index],
            "volume": None,
            "exchange_time": None,
            "open": None,
            "high": None,
            "low": None,
        }
        for key, value in expected.items():
            if key not in actual or actual[key] != value:
                raise AssertionError(
                    f"prefix {index + 1}: {key}: expected {value!r}, got {actual!r}"
                )
        print(f"candidate prefix {index + 1}: {json.dumps(actual, sort_keys=True)}")
    print("Both clients matched their expected offline semantics.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--stage", type=Path, help="create a new persistent staging directory under target"
    )
    args = parser.parse_args()
    if args.stage:
        stage(args.stage)
    else:
        TARGET.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="tradingview-proof-", dir=TARGET) as temporary:
            run(stage(Path(temporary) / "stage"))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, AssertionError, subprocess.SubprocessError) as error:
        print(f"TradingView proof failed: {error}", file=sys.stderr)
        sys.exit(1)
