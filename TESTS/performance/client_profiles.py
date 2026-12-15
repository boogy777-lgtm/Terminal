"""AT-36/84, round 8: Windows GPUI and Android Compose chart profiles.

Python 3.11+, interactive Windows session, offline Cargo cache, and the matching
debug app and androidTest APKs already installed on the selected Android target.
"""

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time
import tomllib


ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps" / "desktop"
PACKAGE = "com.boogy777.terminal"
TEST_CLASS = f"{PACKAGE}.ChartLoadTest"
FIXTURE = "fixture.daily.v1:1"
WORKLOAD = {"bars": 260, "charts": 2, "close": 867090}
EMA = [[9, 21, 50], [100, 200]]
SAMPLES = 31


def command(args, *, timeout=30, **kwargs):
    result = subprocess.run(
        args, cwd=ROOT, timeout=timeout, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", **kwargs,
    )
    if result.returncode:
        raise ValueError(f"{args[0]} exited {result.returncode}: {result.stdout[-3000:].strip()}")
    return result.stdout.strip()


def match(pattern, text):
    found = re.search(pattern, text, re.MULTILINE)
    if not found:
        raise ValueError(f"missing expected field matching {pattern!r}")
    return found[1]


def profile(output, prefix):
    lines = [line.removeprefix(prefix) for line in output.splitlines() if line.startswith(prefix)]
    if len(lines) != 1:
        raise ValueError(f"expected exactly one {prefix!r} JSON line, got {len(lines)}")
    data = json.loads(lines[0])
    if not isinstance(data, dict):
        raise ValueError("chart profile must be a JSON object")
    for key, expected in WORKLOAD.items():
        actual = data.get(key)
        if type(actual) is not int or actual != expected:
            raise ValueError(f"{key}: expected integer {expected}, got {actual!r}")
    if data.get("fixture") != FIXTURE or data.get("warmup_frames") != 8:
        raise ValueError(f"expected {FIXTURE} and 8 warmups, got "
                         f"{data.get('fixture')!r} and {data.get('warmup_frames')!r}")
    samples = data.get("samples_us")
    if not isinstance(samples, list) or len(samples) != SAMPLES or any(
        type(sample) is not int or sample <= 0 for sample in samples
    ):
        raise ValueError(f"expected {SAMPLES} positive integer µs intervals, got {samples!r}")
    return data


def frame_stats(samples):
    ordered = sorted(samples)
    return {
        "samples": len(samples),
        **{f"p{p}_us": ordered[(len(samples) * p + 99) // 100 - 1] for p in (50, 95, 99)},
        "intervals_per_second": round(1_000_000 * len(samples) / sum(samples), 3),
    }


class ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
        (name, ctypes.c_size_t) for name in (
            "PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
            "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage",
        )
    ]


def windows_process(executable, *args, timeout=30):
    """Run one self-contained profile in an empty directory, measuring only its process."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    query = kernel.K32GetProcessMemoryInfo
    query.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessMemoryCounters), wintypes.DWORD]
    query.restype = wintypes.BOOL
    counters = ProcessMemoryCounters()
    counters.cb = ctypes.sizeof(counters)

    def peak_working_set(handle):
        return counters.PeakWorkingSetSize if query(handle, ctypes.byref(counters), counters.cb) else 0

    with tempfile.TemporaryDirectory(prefix="terminal-profile-") as cwd:
        with tempfile.TemporaryFile(dir=cwd) as log, subprocess.Popen(
            [executable, *args], cwd=cwd, stdout=log, stderr=subprocess.STDOUT,
        ) as process:
            handle = kernel.OpenProcess(0x0400 | 0x0010, False, process.pid)  # QUERY_INFORMATION | VM_READ
            deadline = time.monotonic() + timeout
            peak = 0
            try:
                if not handle:
                    raise ctypes.WinError(ctypes.get_last_error())
                while True:
                    peak = max(peak, peak_working_set(handle))
                    try:
                        process.wait(timeout=0.01)
                        break
                    except subprocess.TimeoutExpired:
                        if time.monotonic() >= deadline:
                            raise ValueError(f"{executable.name} exceeded {timeout} seconds")
                after_exit = peak_working_set(handle)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                if handle:
                    kernel.CloseHandle(handle)
            log.seek(0)
            output = log.read().decode("utf-8", errors="replace")
    if process.returncode:
        raise ValueError(f"{executable.name} exited {process.returncode}: {output[-3000:].strip()}")
    if not max(peak, after_exit):
        raise ValueError(f"Windows returned no positive PeakWorkingSetSize for {executable.name}")
    return output, {
        "bytes": max(peak, after_exit),
        "scope": "Process kernel PeakWorkingSetSize high-water, through last successful query; "
                 "queried during run (~10 ms) and after exit; excludes child processes and is not "
                 "a GPU-memory or allocator measure",
        "nonzero_post_exit_query": after_exit > 0,
    }


def windows_facts():
    import winreg

    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
        cpu = winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
    installed_kib = ctypes.c_ulonglong()
    get_ram = ctypes.WinDLL("kernel32", use_last_error=True).GetPhysicallyInstalledSystemMemory
    get_ram.argtypes = [ctypes.POINTER(ctypes.c_ulonglong)]
    get_ram.restype = wintypes.BOOL
    if not get_ram(ctypes.byref(installed_kib)):
        raise ctypes.WinError(ctypes.get_last_error())
    return {"os": platform.platform(), "cpu": cpu, "logical_cpus": os.cpu_count(),
            "installed_ram_bytes": installed_kib.value * 1024}


def locked_versions(lock, names):
    packages = tomllib.loads(lock.read_text(encoding="utf-8"))["package"]
    return {name: next(package["version"] for package in packages if package["name"] == name) for name in names}


def desktop_profile():
    target = DESKTOP / "target"
    rust = command(["rustc", "-vV"])
    command(["cargo", "build", "--manifest-path", DESKTOP / "Cargo.toml", "--offline", "--locked", "-j", "4"],
            env={**os.environ, "CARGO_TARGET_DIR": str(target)}, timeout=600)
    output, peak = windows_process(target / "debug" / "terminal-desktop.exe", "--smoke")
    data = profile(output, "chart_profile=")
    if data.get("symbol") != "SBER" or data.get("seed") != 1 or data.get("ema") != EMA:
        raise ValueError("Desktop report does not identify SBER seed 1 and both expected EMA groups")
    return {
        **windows_facts(),
        "abi": match(r"^host: (\S+)$", rust),
        "build": "Cargo dev (native Windows interactive session)",
        "versions": {"rustc": rust.splitlines()[0],
                     **locked_versions(DESKTOP / "Cargo.lock", ("terminal-desktop", "gpui", "gpui-kit"))},
        "frame_scope": data["clock"],
        "input": "GPUI mouse-move dispatch in each timed interval; alternating panes",
        "viewport_logical_px": data["viewport_logical_px"],
        "visible_bars": data["visible_bars"],
        **frame_stats(data["samples_us"]),
        "peak_working_set": peak,
    }


def android_profile(adb, serial):
    def shell(*args, timeout=30):
        return command([adb, "-s", serial, "shell", *args], timeout=timeout)

    output = shell("am", "instrument", "-w", "-r", "-e", "class", TEST_CLASS,
                   f"{PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner", timeout=120)
    if (re.findall(r"^INSTRUMENTATION_CODE: (-?\d+)$", output, re.MULTILINE) != ["-1"]
            or re.findall(r"^INSTRUMENTATION_STATUS: class=(.+)$", output, re.MULTILINE) != [TEST_CLASS] * 2
            or not re.search(r"^OK \(1 test\)$", output, re.MULTILINE)
            or re.search(r"^INSTRUMENTATION_STATUS_CODE: -\d+", output, re.MULTILINE)):
        raise ValueError(f"expected one passing {TEST_CLASS} instrumentation test: {output[-3000:]}")
    data = profile(output, "INSTRUMENTATION_STATUS: chart_profile=")
    heaps = {key: data.get(key) for key in ("peak_rss_bytes", "managed_bytes", "native_bytes")}
    if any(type(value) is not int or value <= 0 for value in heaps.values()):
        raise ValueError(f"expected positive integer Android process byte counters, got {heaps!r}")
    if (data.get("frame_scope"), data.get("peak_rss_scope"), data.get("heap_scope")) != (
        "paired_compose_draw_completion_monotonic", "process_lifetime_VmHWM", "process_allocated_after_workload",
    ):
        raise ValueError("unexpected Android frame or memory measurement scope")

    package = shell("dumpsys", "package", PACKAGE)
    abi = match(r"^\s*primaryCpuAbi=(\S+)", package)
    if abi == "null":
        raise ValueError("Android package has no reported primary native ABI")
    app_config = (ROOT / "app/build.gradle.kts").read_text(encoding="utf-8")
    project_config = (ROOT / "build.gradle.kts").read_text(encoding="utf-8")
    cpu_info = shell("cat", "/proc/cpuinfo")
    guest_cpu = re.search(r"^(?:model name|Hardware)\s*:\s*(.+)$", cpu_info, re.MULTILINE)
    return {
        "os": f"Android {shell('getprop', 'ro.build.version.release')}",
        "sdk": int(shell("getprop", "ro.build.version.sdk")),
        "model": shell("getprop", "ro.product.model"),
        "guest_cpu": guest_cpu[1] if guest_cpu else None,
        "device_primary_abi": shell("getprop", "ro.product.cpu.abi"),
        "abi": abi,
        "os_visible_ram_bytes": 1024 * int(match(r"^MemTotal:\s+(\d+)\s+kB", shell("cat", "/proc/meminfo"))),
        "emulator": serial.startswith("emulator-") or shell("getprop", "ro.kernel.qemu") == "1",
        "debuggable": re.search(r"^\s*(?:pkgFlags|flags)=\[[^\]\n]*\bDEBUGGABLE\b", package, re.MULTILINE) is not None,
        "runtime": "ART; AndroidJUnitRunner in the target application process",
        "versions": {
            "installed_app": match(r"^\s*versionName=(.+)$", package),
            "configured": {
                "compose_bom": match(r"androidx\.compose:compose-bom:([^\" ]+)", app_config),
                "runner": match(r"androidx\.test:runner:([^\" ]+)", app_config),
                "ndk": match(r'val ndkRevision = "([^"]+)"', app_config),
                "kotlin": match(r'id\("org\.jetbrains\.kotlin\.android"\) version "([^"]+)"', project_config),
                "rust": tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"],
                **locked_versions(ROOT / "Cargo.lock", ("uniffi",)),
            },
        },
        "frame_scope": "monotonic intervals between paired Compose draw completions, not GPU/display timing",
        "input": "real touchscreen dispatch verified before timing; linked cursor state set during timing",
        "visible_bars": "responsive PriceChart default viewport, not fixed to Desktop's visible count",
        **frame_stats(data["samples_us"]),
        "memory": {
            **heaps,
            "peak_rss_scope": "target process lifetime VmHWM queried after workload, before test exit",
            "heap_scope": "ART used heap and Debug.getNativeHeapAllocatedSize at workload end; "
                          "not peaks, not additive to RSS, and not attributed to Rust",
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", required=True, help="path to adb.exe")
    parser.add_argument("-s", required=True, metavar="SERIAL", help="explicit Android target selector")
    args = parser.parse_args()
    try:
        if sys.platform != "win32":
            raise ValueError("requires Windows and an interactive desktop")
        adb = Path(args.adb).resolve(strict=True)
        desktop = desktop_profile()
        android = android_profile(adb, args.s)
    except (OSError, ValueError, KeyError, StopIteration, subprocess.SubprocessError) as error:
        print(f"{Path(__file__).name}: expected valid Desktop and Android profiles; {error}\n"
              f"Repro: python TESTS/performance/client_profiles.py --adb \"{args.adb}\" -s {args.s}",
              file=sys.stderr)
        return 1
    print(json.dumps({
        "workload": {**WORKLOAD, "fixture": FIXTURE, "symbol": "SBER", "seed": 1, "ema": EMA,
                     "cursor": "repeated sweep from latest through newest 24 daily bars", "warmup_frames": 8},
        "statistics": "nearest-rank quantiles; throughput is observed cursor frame intervals per second",
        "desktop": desktop,
        "android": android,
        "comparison": "Separate observations, not a speed ranking: host/emulator scheduling, debug builds, "
                      "viewport, input, timing boundaries and memory metrics differ.",
    }, ensure_ascii=True, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
