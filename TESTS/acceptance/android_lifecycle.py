"""AT-37/42/48, round 8. Python 3.11+, Android 7+, adb, installed debug + test APKs.

Run on a test device with a nonempty demo list. This intentionally force-stops Terminal.
Build terminal-daemon first, then python TESTS/acceptance/android_lifecycle.py -s SERIAL.
"""
import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
from tempfile import TemporaryDirectory
import time
import uuid

from android_owner import DAEMON, PACKAGE, lines, process, tunnel


@contextmanager
def serve(store, token, *, ticking):
    flags = ["--demo-tick-ms", "50"] if ticking else []
    with process([DAEMON, "--store", store, "--serve", "0", *flags],
                 env=dict(os.environ, TERMINAL_READ_TOKEN=token),
                 stdout=subprocess.PIPE, stderr=subprocess.PIPE) as daemon:
        initial = json.loads(next(lines(daemon.stdout)))
        address = next(lines(daemon.stderr))
        match = re.fullmatch(r"Terminal read endpoint: http://127\.0\.0\.1:(\d+)", address)
        if not match or initial["quality"] != "demo":
            raise AssertionError("Expected a loopback demo owner")
        yield int(match[1]), initial


def read(port, token, resource):
    http = HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        http.request("GET", f"/v1/{resource}", headers={"Authorization": f"Bearer {token}"})
        response = http.getresponse()
        data = response.read(65_537)
        if response.status != 200 or len(data) > 65_536:
            raise AssertionError(f"Unexpected {resource} reply: {response.status}, {len(data)} bytes")
        return json.loads(data)
    finally:
        http.close()


@contextmanager
def instrument(adb, phase, test="ProcessRecoveryTest", **fields):
    name = f"{PACKAGE}.{test}"
    if not all(re.fullmatch(r"[A-Za-z0-9._:-]+", str(value)) for value in fields.values()):
        raise ValueError("Invalid instrumentation value")
    flags = " ".join(f"-e {key} {value}" for key, value in fields.items())
    with process([*adb, "shell", "-T"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                 stderr=subprocess.STDOUT) as runner:
        # A temporary read key belongs only in the transient device shell, not command arguments.
        runner.stdin.write(f"am instrument -w -r -e class {name} -e processPhase {phase} {flags} "
                           f"{PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner\n")
        runner.stdin.close()
        output = lines(runner.stdout)
        prefix = "INSTRUMENTATION_STATUS: process_receipt="
        failure = None
        for line in output:
            if line.startswith("INSTRUMENTATION_STATUS: stack="):
                # Identify the failure without printing test arguments or credentials.
                failure = line.partition("stack=")[2].partition(":")[0]
            if line.startswith(prefix):
                yield json.loads(line[len(prefix):])
                break
        else:
            raise AssertionError(f"{name}: no {phase} receipt ({failure or 'runner stopped'}); "
                                 "check demo selection and device TestRunner log")
        if phase == "recover":
            if "OK (1 test)" not in list(output) or runner.wait(timeout=10):
                raise AssertionError(f"{name}: recovery assertions failed")


def check(adb):
    def device(*args):
        return subprocess.check_output([*adb, *args], timeout=15, encoding="utf-8").strip()

    def assert_stopped():
        result = subprocess.run([*adb, "shell", "pidof", PACKAGE], capture_output=True, timeout=10)
        if result.returncode != 1 or result.stdout.strip() or result.stderr.strip():
            raise AssertionError("Terminal process still alive or device status unknown")

    recovery_id = uuid.uuid4()
    with instrument(adb, "arm", "DailyCatchUpTest", recoveryId=recovery_id) as seed:
        if int(device("shell", "pidof", PACKAGE)) != seed["pid"]:
            raise AssertionError("Wrong checkpoint writer")
        device("shell", "am", "force-stop", PACKAGE)
        assert_stopped()
    with instrument(adb, "recover", "DailyCatchUpTest", recoveryId=recovery_id) as result:
        if (result["pid"] == seed["pid"] or result["saved_at"] != seed["saved_at"]
                or result["gap_ms"] != 86_400_000 or result["cached_rows"] != seed["rows"]
                or result["rows"] != seed["rows"] + 1 or (result["ready"], result["unready"]) != (2, 0)):
            raise AssertionError("Expected new Android PID and one complete daily catch-up")
        if not (0 < result["backfill_us"] + result["recompute_us"] <= result["source_to_draw_us"]
                and result["cached_draw_us"] > 0):
            raise AssertionError("Invalid daily recovery timing")
    print(f"Daily catch-up from PID {seed['pid']}: {json.dumps(result, sort_keys=True)}")

    with TemporaryDirectory() as folder:
        token = secrets.token_urlsafe(36)
        store = Path(folder) / "owner.db"
        with instrument(adb, "arm") as before:
            if int(device("shell", "pidof", PACKAGE)) != before["pid"]:
                raise AssertionError("Reported PID is not the active Terminal process")
            with serve(store, token, ticking=True) as (port, initial):
                device("shell", "am", "force-stop", PACKAGE)
                assert_stopped()
                stopped = int(read(port, token, "snapshot")["seq"])
                if stopped < int(initial["seq"]):
                    raise AssertionError("Owner cursor regressed")
                # The native demo clock advances one synthetic day every 50 ms.
                # Require a crossing *after* process death, not just an old outbox entry.
                deadline = time.monotonic() + 15
                while True:
                    pending = read(port, token, "alerts")
                    gap = [a for a in pending["alerts"] if int(a["cursor"]) > stopped]
                    if gap:
                        break
                    if pending["more"] or time.monotonic() >= deadline:
                        raise AssertionError(f"No observable post-stop crossing after cursor {stopped}")
                    time.sleep(0.1)
                assert_stopped()
        # Restart the owner as well. A memory-only queue cannot satisfy this check.
        with serve(store, token, ticking=False) as (port, restored):
            page = read(port, token, "alerts")
            if page["snapshot_id"] != restored["snapshot_id"] or int(restored["seq"]) <= stopped:
                raise AssertionError("Owner did not restore its cursor and alert binding")
            if page["alerts"][:len(pending["alerts"])] != pending["alerts"]:
                raise AssertionError("Pending alerts changed across owner restart")
            alert = gap[0]["cursor"]
            with tunnel(adb, port) as reverse:
                with instrument(adb, "recover", expectedCursor=before["cursor"], expectedKey=before["key"],
                                expectedPage=before["page"], ownerPort=reverse, ownerToken=token,
                                alertCursor=alert) as after:
                    if before["pid"] == after["pid"]:
                        raise AssertionError("Android did not start a fresh process")
                    for field in ("key", "page", "cursor", "rows", "close"):
                        if before[field] != after[field]:
                            raise AssertionError(f"Demo recovery mismatch: {field}")
                if read(port, token, "alerts") != page:
                    raise AssertionError("Viewing an alert acknowledged or changed the outbox")
            print(f"API {device('shell', 'getprop', 'ro.build.version.sdk')}: "
                  f"new PID {before['pid']} -> {after['pid']}, {before['rows']} daily bars, "
                  f"owner cursor {stopped} -> {restored['seq']}, alert {alert} persisted and displayed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-s", "--serial", required=True)
    parser.add_argument("--adb", default="adb")
    options = parser.parse_args()
    check([options.adb, "-s", options.serial])
