#!/usr/bin/env python3
"""Round 31. Replay the pinned RND-001 installer on the updated upstream tree.
Linux x86_64, Python 3.12.16, Git 2.56.1, Rust 1.99.1. See ../RND-006.md.
Run: python3 native.py ANALYTICS FORK UPSTREAM EMPTY_OUTPUT_DIRECTORY
"""
import argparse
from hashlib import sha256
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

FORK = "e20d9f790649f0e5068ab71e74aa722a671aa266"
PREVIOUS = "9de018c185a27e31bad5def2b023323004baf166"
CURRENT = "8dbc50b4d2e98a7198d3e7bc01b8a3a04f551443"
ZIP = "0d384d44b15126ff7c56042d004c3ffa80dae9646d379eb413db3abceb8b86e5"
RUNNER = "6354023ebedca91686a4f24813787c3af986c9406bcfb4ec4c5c7d96b2903f2a"


def check(path, actual, expected):
    if actual != expected:
        raise SystemExit(f"{path}: expected {expected}, got {actual}. See native.py --help")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("analytics", "fork", "upstream", "output"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    package = args.analytics / "dist/terminal-analytics-0.1.0.zip"
    source = args.analytics / "tests/native"
    check(package, sha256(package.read_bytes()).hexdigest(), ZIP)
    check(source, sha256((source / "run.py").read_bytes()).hexdigest(), RUNNER)
    for repo, expected in ((args.fork, FORK), (args.upstream, CURRENT)):
        head = subprocess.check_output(["git", "-C", repo, "rev-parse", "HEAD"], text=True)
        check(repo, head.strip(), expected)
        subprocess.run(["git", "-C", repo, "diff", "--quiet", "HEAD", "--"], check=True)

    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    for name in ("runtime", "cli"):
        check(out / name, (out / name).exists(), False)
    env = dict(os.environ, RUSTUP_TOOLCHAIN="1.99.1", CARGO_TARGET_DIR=str(out / "target"),
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0")
    with tempfile.TemporaryDirectory() as work:
        native = shutil.copytree(source, Path(work) / "native")
        runner = native / "run.py"
        original = runner.read_text()
        check(runner, original.count(PREVIOUS), 1)
        runner.write_text(original.replace(PREVIOUS, CURRENT))

        def run(script, *arguments):
            subprocess.run([sys.executable, "-B", native / script, *arguments], check=True, env=env)

        run("run.py", package, args.fork, args.upstream, "--sqlite", "--runtime-dir", out / "runtime")
        run("daily.py", args.fork, args.upstream, out / "runtime")
        run("bridge.py", args.fork, args.upstream, out / "cli")
    check(package, sha256(package.read_bytes()).hexdigest(), ZIP)


if __name__ == "__main__":
    main()
