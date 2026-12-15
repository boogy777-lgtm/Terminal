"""AT-82: release SQLite history and archive profiles in fresh Windows processes."""
import argparse
from contextlib import ExitStack
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import tempfile

from client_profiles import ROOT, windows_process


PROFILES = {"backfill": "terminal-storage", "archive": "terminal-archive-yandex"}
# Working-set budgets for these Windows x64 fixtures, including native SQLite.
PEAK = 64 * 1024**2
GROWTH = 16 * 1024**2


def build(package, example):
    target = ROOT / Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    subprocess.run(["cargo", "build", "--release", "--locked", "--offline", "-j", "2",
                    "-p", package, "--example", example, "--target-dir", target],
                   cwd=ROOT, check=True)
    return target / "release/examples" / f"{example}.exe"


def measure(name):
    example = f"{name}_profile"
    executable = build(PROFILES[name], example)
    baseline = None
    for scale in (1, 10, 100):
        output, peak = windows_process(executable, str(scale), timeout=900)
        if not any(line.startswith(f"{scale}x ") for line in output.splitlines()):
            raise AssertionError(f"{example}: no {scale}x receipt")
        used = peak["bytes"]
        if baseline is None:
            baseline = used
        print(output.rstrip())
        print(f"{name} {scale}x peak_working_set={used} growth={used - baseline:+} bytes", flush=True)
        if used > PEAK or used - baseline > GROWTH:
            raise AssertionError(f"{example} {scale}x exceeds {PEAK} B peak or {GROWTH} B growth")


class IoCounters(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint64) for name in (
        "read_ops", "write_ops", "other_ops", "read_bytes", "write_bytes", "other_bytes",
    )]


def overlap():
    """NFR-10: independent processes and stores, competing for the same host resources."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.GetProcessIoCounters.argtypes = [wintypes.HANDLE, ctypes.POINTER(IoCounters)]
    kernel.GetProcessIoCounters.restype = wintypes.BOOL

    def written(handle):
        counters = IoCounters()
        if not kernel.GetProcessIoCounters(handle, ctypes.byref(counters)):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters.write_bytes

    live = build("terminal-daemon", "intrabar")
    loads = [(build(PROFILES[name], f"{name}_profile"), scale)
             for name, scale in (("archive", "10"), ("backfill", "100"))]
    with ExitStack() as stack:
        workers = []
        for executable, scale in loads:
            log = stack.enter_context(tempfile.TemporaryFile())
            proc = stack.enter_context(subprocess.Popen(
                [executable, scale], stdout=log, stderr=subprocess.STDOUT))
            stack.callback(proc.kill)
            handle = kernel.OpenProcess(0x0400, False, proc.pid)
            if not handle:
                raise ctypes.WinError(ctypes.get_last_error())
            stack.callback(kernel.CloseHandle, handle)
            workers.append((executable.stem, proc, handle, log))
        before = [written(handle) for _, _, handle, _ in workers]
        result = subprocess.check_output([live], timeout=90, encoding="utf-8")
        after = [written(handle) for _, _, handle, _ in workers]
        for (name, proc, _, log), start, end in zip(workers, before, after, strict=True):
            if proc.wait(timeout=180):
                log.seek(0)
                raise AssertionError(f"{name}: {log.read().decode(errors='replace')[-1000:]}")
            # Exclude an overlap consisting only of startup and diagnostic output.
            if end - start < 1024**2:
                raise AssertionError(f"{name}: only {end - start} bytes written during owner run")
            print(f"{name}: overlapping process writes {end - start} bytes")
        print(result.strip())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=[*PROFILES, "overlap"])
    options = parser.parse_args()
    if os.name != "nt":
        parser.error("Use cargo run --release --example directly for portable heap measurements")
    if options.profile == "overlap":
        overlap()
    else:
        for profile in ([options.profile] if options.profile else PROFILES):
            measure(profile)
