#!/usr/bin/env python3
"""AT-95 cross-process Android startup; installed APKs and isolated emulator required."""

import argparse
import json
import re
import subprocess
import sys
import time
import uuid


PACKAGE = "com.boogy777.terminal"
RUNNER = f"{PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner"
TEST = f"{PACKAGE}.StartupProfileTest#cachedAndCurrentDrawsWithOptionalWorkStalled"
STATUS = re.compile(r"^INSTRUMENTATION_STATUS: (startup_\w+)=(\{.*\})$")


def command(args, timeout, *, allowed=(0,)):
    result = subprocess.run(
        args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, encoding="utf-8", errors="replace", timeout=timeout,
    )
    if result.returncode not in allowed:
        raise RuntimeError(f"Command failed ({result.returncode}): {args!r}\n{result.stdout}")
    return result


def instrument(adb, phase, fixture_id, timeout, mode=None):
    args = [
        *adb, "shell", "am", "instrument", "-w", "-r",
        "-e", "class", TEST,
        "-e", "startupPhase", phase,
        "-e", "startupId", fixture_id,
    ]
    if mode is not None:
        args += ["-e", "startupMode", mode]
    started = time.time_ns() // 1_000_000
    result = command([*args, RUNNER], timeout)
    print(result.stdout, end="" if result.stdout.endswith("\n") else "\n", flush=True)
    if "OK (1 test)" not in result.stdout or "FAILURES!!!" in result.stdout:
        raise RuntimeError(f"Instrumentation phase {phase} did not pass")
    statuses = {}
    for line in result.stdout.splitlines():
        match = STATUS.match(line.strip())
        if match:
            statuses.setdefault(match.group(1), []).append(json.loads(match.group(2)))
    print(json.dumps({
        "host_phase": phase, "fixture_id": fixture_id,
        "host_start_ms": started, "host_end_ms": time.time_ns() // 1_000_000,
        "deadline_seconds": timeout,
    }), flush=True)
    return statuses


def one(statuses, key):
    values = statuses.get(key, [])
    if len(values) != 1:
        raise AssertionError(f"Expected one {key} receipt, got {len(values)}")
    return values[0]


def process_ids(adb):
    result = command([*adb, "shell", "pidof", PACKAGE], 15, allowed=(0, 1))
    if result.returncode == 1 and not result.stdout.strip():
        return []
    if result.returncode != 0:
        raise RuntimeError(f"Cannot determine app PID: {result.stdout}")
    return [int(value) for value in result.stdout.split()]


def stop_and_check(adb, pid=None):
    command([*adb, "shell", "am", "force-stop", PACKAGE], 15)
    remaining = process_ids(adb)
    if remaining:
        raise AssertionError(f"App process remains after force-stop: {remaining}")
    if pid is not None:
        result = command([*adb, "shell", "test", "-d", f"/proc/{pid}"], 15, allowed=(0, 1))
        if result.returncode == 0:
            raise AssertionError(f"Seed/measurement PID {pid} still exists after force-stop")


def verify_profiles(statuses, mode, pid, seeded_at):
    profiles = statuses.get("startup_profile", [])
    expected = ["cold_process", "warm_activity"] if mode == "demo" else ["offline_process"]
    if [profile["run"] for profile in profiles] != expected:
        raise AssertionError(f"Expected profiles {expected}, got {profiles!r}")
    for profile in profiles:
        if profile["pid"] != pid:
            raise AssertionError("Profile PID differs from measurement PID")
        draws = profile["draw_us"]
        if draws["shell"] is None or draws["cached"] is None:
            raise AssertionError(f"Missing shell/cache draw: {draws}")
        if draws["shell"] > draws["cached"]:
            raise AssertionError(f"Shell did not precede cache: {draws}")
        if mode == "offline":
            if draws["chart"] is not None or draws["analytics"] is not None:
                raise AssertionError(f"Offline cache claimed current readiness: {draws}")
        elif draws["chart"] is None or draws["analytics"] is None:
            raise AssertionError(f"Missing current chart/analytics draw: {draws}")
        if profile["reservation_peak_bytes"] > 128 * 1024 * 1024:
            raise AssertionError("Native scheduler reservation budget exceeded")
        if profile["peak_rss_bytes"] <= 0:
            raise AssertionError("Missing process VmHWM")
        if ("сохранено" not in profile["cached_visible_text"]
                or profile["cached_cursor"] not in profile["cached_visible_text"]):
            raise AssertionError("Missing visibly rendered cache cursor or age")
        if profile["run"] in ("cold_process", "offline_process") and profile["cached_saved_at_ms"] != seeded_at:
            raise AssertionError("Visible checkpoint is not the previous process's fixture")


def run_case(adb, mode, timeout):
    fixture_id = uuid.uuid4().hex
    failure = None
    try:
        seed = one(instrument(adb, "seed", fixture_id, timeout, mode), "startup_seed")
        if seed["id"] != fixture_id or seed["mode"] != mode:
            raise AssertionError(f"Unexpected seed receipt: {seed}")
        seed_pid = int(seed["pid"])
        stop_and_check(adb, seed_pid)
        measured = instrument(adb, "measure", fixture_id, timeout)
        measure = one(measured, "startup_measure")
        pid = int(measure["pid"])
        if (measure["id"] != fixture_id or measure["mode"] != mode
                or int(measure["seed_pid"]) != seed_pid or pid == seed_pid
                or measure["saved_at_ms"] != seed["saved_at_ms"]):
            raise AssertionError(f"Seed/measurement identity mismatch: {seed}, {measure}")
        verify_profiles(measured, mode, pid, seed["saved_at_ms"])
        stop_and_check(adb, pid)
    except BaseException as error:
        failure = error
    finally:
        try:
            # Also stops a timed-out or interrupted instrumentation before touching its data.
            stop_and_check(adb)
            cleanup = one(instrument(adb, "cleanup", fixture_id, timeout), "startup_cleanup")
            if (cleanup["id"] != fixture_id or not cleanup["preferences_verified"]
                    or not cleanup["fixture_removed"]):
                raise AssertionError(f"Cleanup verification failed: {cleanup}")
            stop_and_check(adb, int(cleanup["pid"]))
        except BaseException as error:
            if failure is None:
                failure = error
            else:
                print(f"Cleanup also failed for fixture {fixture_id}: {error}", file=sys.stderr, flush=True)
                print(f"Retry cleanup: startupPhase=cleanup startupId={fixture_id}", file=sys.stderr, flush=True)
    if failure is not None:
        raise failure


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", default="adb", help="adb executable")
    parser.add_argument("--serial", required=True, help="explicit isolated emulator serial")
    parser.add_argument("--isolated", required=True, action="store_true",
                        help="confirm no concurrent app, tests, or preference writers")
    parser.add_argument("--network-disabled", required=True, action="store_true",
                        help="confirm emulator Wi-Fi and mobile data were disabled externally")
    parser.add_argument("--phase-timeout", type=int, default=240, help="host deadline per phase in seconds")
    args = parser.parse_args()
    if not re.fullmatch(r"emulator-\d+", args.serial):
        parser.error("--serial must explicitly name an emulator (emulator-N)")
    if args.phase_timeout <= 0:
        parser.error("--phase-timeout must be positive")
    adb = [args.adb, "-s", args.serial]
    if command([*adb, "get-state"], 15).stdout.strip() != "device":
        raise RuntimeError("Selected emulator is not ready")
    avd = command([*adb, "emu", "avd", "name"], 15).stdout.strip()
    if not avd or avd.startswith("KO"):
        raise RuntimeError(f"Cannot identify selected emulator: {avd!r}")
    if process_ids(adb):
        raise RuntimeError("App already running: stop it before using the isolated emulator")
    print(json.dumps({
        "serial": args.serial, "avd": avd, "network": "host-disabled-confirmed",
        "timing_scope": "activity-construction-to-first-draw; not power-on or launcher latency",
        "memory_scope": "process-lifetime VmHWM and scheduler reservation peak",
        "phase_timeout_seconds": args.phase_timeout,
    }), flush=True)
    run_case(adb, "demo", args.phase_timeout)
    run_case(adb, "offline", args.phase_timeout)
    print("AT-95 startup profiles passed", flush=True)


if __name__ == "__main__":
    main()
