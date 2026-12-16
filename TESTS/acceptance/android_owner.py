"""AT-39/40: Android 7+, installed debug and test APKs, adb, local debug daemon.

Run python TESTS/acceptance/android_owner.py [-s SERIAL] on a test device.
Only a temporary synthetic store and an ephemeral read token are used.
"""
import argparse
import base64
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
import time


ROOT = Path(__file__).resolve().parents[2]
DAEMON = ROOT / "target/debug" / ("terminal-daemon.exe" if os.name == "nt" else "terminal-daemon")
PACKAGE = "com.boogy777.terminal"
TEST = f"{PACKAGE}.OwnerUiTest#disconnectKeepsStaleSnapshotUntilFullResync"


def lines(stream):
    queue = Queue()

    def consume():
        for line in stream:
            queue.put(line.strip())
        queue.put(None)

    Thread(target=consume, daemon=True).start()
    deadline = time.monotonic() + 70
    try:
        while (line := queue.get(timeout=max(0, deadline - time.monotonic()))) is not None:
            yield line
    except Empty as exc:
        raise TimeoutError("Timed out waiting for the Android owner test") from exc


@contextmanager
def process(args, **options):
    child = subprocess.Popen(args, encoding="utf-8", errors="replace", **options)
    with child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)


@contextmanager
def tunnel(adb, host_port, device_port=None):
    # Android 7 accepts reverse tcp:0 but returns no usable allocated port.
    # Reuse the host's OS-assigned port unless reconnecting an existing client.
    port = device_port or host_port
    address = f"tcp:{port}"
    command = [*adb, "reverse"]
    subprocess.run([*command, "--no-rebind", address, f"tcp:{host_port}"],
                   stdout=subprocess.DEVNULL, check=True, timeout=10)
    try:
        yield port
    except BaseException as failure:
        try:
            subprocess.run([*command, "--remove", address], check=True, timeout=10)
        except (OSError, subprocess.SubprocessError) as cleanup:
            failure.add_note(f"Could not remove reverse {address}: {cleanup}")
        raise
    else:
        subprocess.run([*command, "--remove", address], check=True, timeout=10)


@contextmanager
def owner_test(adb, test, token):
    with process([*adb, "shell", "-T"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                 stderr=subprocess.STDOUT) as runner:
        output = lines(runner.stdout)

        def start(port):
            # Feed the synthetic key via stdin, never in host arguments or diagnostics.
            runner.stdin.write(
                f"am instrument -w -r -e class '{test}' -e ownerPort {port} "
                f"-e ownerToken '{token}' {PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner\n"
            )
            runner.stdin.close()

        def expect(stage):
            for line in output:
                if line == f"INSTRUMENTATION_STATUS: owner_stage={stage}":
                    return
            raise AssertionError(f"{test}: did not reach {stage}")

        yield start, expect
        result = list(output)
        if runner.wait(timeout=5) or "OK (1 test)" not in result:
            raise AssertionError(f"{test}: resynchronization failed")


def check(adb):
    with TemporaryDirectory() as folder:
        token = secrets.token_urlsafe(36)
        store = Path(folder) / "demo.db"

        @contextmanager
        def owner(device_port=None):
            change = ["--periods", "21,50,233", "--expected", "1"] if device_port else []
            with process([DAEMON, "--store", store, "--serve", "0", *change],
                         env=dict(os.environ, TERMINAL_READ_TOKEN=token),
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE) as daemon:
                publication = json.loads(next(lines(daemon.stdout)))
                endpoint = next(lines(daemon.stderr))
                if not endpoint.startswith("Terminal read endpoint: http://127.0.0.1:"):
                    raise RuntimeError("Expected a loopback listener")
                expected = ("2", "261") if device_port else ("1", "260")
                if (publication["config_revision"], publication["seq"]) != expected:
                    raise AssertionError(f"Unexpected daemon generation, expected {expected}")
                host_port = int(endpoint.rsplit(":", 1)[1])
                with tunnel(adb, host_port, device_port) as port:
                    yield port

        with ExitStack() as servers:
            with owner_test(adb, TEST, token) as (start, expect):
                with owner() as port:
                    start(port)
                    expect("disconnect")
                expect("resume")
                servers.enter_context(owner(port))
        print("Android -> daemon: revision 1 / 260, disconnected + stale, revision 2 / 261, closed")


def workspace(adb):
    desktop = ROOT / "apps/desktop/target/debug" / (
        "terminal-desktop.exe" if os.name == "nt" else "terminal-desktop")
    result = subprocess.run(
        [*adb, "shell", "am", "instrument", "-w", "-r", "-e", "class", f"{PACKAGE}.WorkspaceTest",
         "-e", "returnDemoWorkspace", "1", f"{PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner"],
        timeout=75, encoding="utf-8", errors="replace", stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT)
    output = result.stdout
    if (result.returncode or "OK (1 test)" not in output.splitlines()
            or re.search(r"(?m)^INSTRUMENTATION_STATUS_CODE: -[12]\s*$", output)):
        # Never forward arbitrary exception messages or the workspace payload.
        error = re.search(
            r"(?m)^(?:INSTRUMENTATION_STATUS: stack=)?[ \t]*"
            r"(?:(?:java\.lang|java\.io|kotlin|androidx\.compose\.ui\.test|"
            r"org\.junit|junit\.framework)\.)?"
            r"(ComposeTimeoutException|AssertionError|IllegalStateException|"
            r"IllegalArgumentException|NullPointerException|IOException|RuntimeException|"
            r"UnsupportedOperationException|SecurityException|ComparisonFailure|Exception|Error)"
            r"(?::|$)", output)
        location = re.search(r"\bWorkspaceTest\.kt:(\d+)\b", output)
        kind = error.group(1) if error else "unknown error"
        where = f"WorkspaceTest.kt:{location.group(1)}" if location else "location unavailable"
        state = re.search(
            r"\bphase=(?:chart-(?:SBER|GAZP)|spread-SBER|select-widget|select-tab|journal) "
            r"busy=(?:true|false) preview=(?:Loading|Missing|Unsupported|Chart|Spread) "
            r"binding=(?:none|SBER|GAZP|other) notice=(?:none|present)\b", output)
        detail = f"; {state.group()}" if state else ""
        raise AssertionError(f"Android WorkspaceTest instrumentation failed: {kind} at {where}{detail}")
    prefix = "INSTRUMENTATION_STATUS: demo_workspace="
    documents = [line[len(prefix):] for line in output.splitlines() if line.startswith(prefix)]
    if len(documents) != 1:
        raise AssertionError(f"Expected one portable demo workspace from Android WorkspaceTest; got {len(documents)}")
    with TemporaryDirectory() as folder:
        def run(flag, path):
            subprocess.run([desktop, flag, path], cwd=ROOT, timeout=15, check=True,
                           env=dict(os.environ, LOCALAPPDATA=folder))

        original, mobile, restored = [Path(folder) / f"{name}.json"
                                      for name in ("default", "mobile", "restored")]
        mobile.write_bytes(base64.b64decode(documents[0], validate=True))
        run("--export-default-workspace", original)
        expected = json.loads(original.read_bytes())
        expected["active"] = 1  # The Android test selects the second tab.
        if json.loads(mobile.read_bytes()) != expected:
            raise AssertionError("Android changed the demo bindings")
        run("--import-workspace", mobile)
        run("--export-workspace", restored)
        if json.loads(restored.read_bytes()) != expected:
            raise AssertionError("Desktop did not restore the Android workspace")
    print("Desktop -> Android -> Desktop: active tab, pinned GAZP, groups and widgets preserved")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-s", "--serial")
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--desktop", action="store_true", help="round-trip the native demo workspace")
    options = parser.parse_args()
    command = [options.adb, *(["-s", options.serial] if options.serial else [])]
    if options.desktop:
        workspace(command)
    check(command)
