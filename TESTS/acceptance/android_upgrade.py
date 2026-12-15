"""AT-59. Upgrade an older debug app in place on a test AVD, with a running demo owner.

Build both debug APKs and terminal-daemon first. The fixture injects only the wire
version of a pinned owner publication. The real owner continues on its own clock.
"""
import argparse
from contextlib import closing, contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import re
import secrets
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread

from android_lifecycle import read, serve
from android_owner import PACKAGE, ROOT, owner_test, tunnel


APKS = ROOT / "app/build/outputs/apk"
TEST = f"{PACKAGE}.OwnerUiTest#retainsLastSnapshotUntilCompatibleServerReturns"


def version(adb):
    info = subprocess.check_output([*adb, "shell", "dumpsys", "package", PACKAGE],
                                   encoding="utf-8", timeout=15)
    match = re.search(r"\bversionCode=(\d+)", info)
    if not match:
        raise ValueError("Install the previous debug APK on the test AVD first")
    return int(match[1])


def upgrade(adb):
    apk = APKS / "debug/app-debug.apk"
    tests = APKS / "androidTest/debug/app-debug-androidTest.apk"
    metadata = json.loads((apk.parent / "output-metadata.json").read_text(encoding="utf-8"))
    old = version(adb)
    new = metadata["elements"][0]["versionCode"]
    if metadata["applicationId"] != PACKAGE or old >= new or not tests.is_file():
        raise ValueError(f"Expected two debug APKs and a newer build; installed={old}, build={new}")
    for path in (apk, tests):
        subprocess.run([*adb, "install", "-r", path], check=True, timeout=100)
    installed = subprocess.check_output([*adb, "shell", "pm", "path", PACKAGE],
                                        encoding="utf-8", timeout=10).strip().removeprefix("package:")
    received = subprocess.check_output([*adb, "exec-out", "cat", installed], timeout=30)
    if version(adb) != new or hashlib.sha256(received).digest() != hashlib.sha256(apk.read_bytes()).digest():
        raise AssertionError("PackageManager did not install the verified app bytes")
    return old, new


@contextmanager
def version_peer(snapshot, token):
    class Peer(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def setup(self):
            super().setup()
            self.connection.settimeout(4)

        def log_message(self, *args):
            pass  # No HTTP request data in test diagnostics.

        def do_GET(self):
            if self.path != "/v1/snapshot" or self.headers.get("Authorization") != f"Bearer {token}":
                self.send_error(403)
                return
            body = json.dumps({**snapshot, "version": self.server.version}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            # Like the device-side fixture, close explicitly. An implicit FIN
            # can make the next non-retrying read hit a stale pooled socket.
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
            self.server.reads += 1

    with HTTPServer(("127.0.0.1", 0), Peer) as server:
        server.version = snapshot["version"]
        server.reads = 0
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def database(path, seed):
    # Inspect only after owner exit. Compare the schema and every original input
    # byte; later writes are expected, but only from the same demo candle stream.
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        if db.execute("PRAGMA quick_check").fetchone() != ("ok",):
            raise AssertionError("Owner store integrity check failed")
        schema = tuple(db.execute("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name"))
        versions = tuple(db.execute(f"PRAGMA {name}").fetchone()[0]
                         for name in ("application_id", "user_version"))
        prefix = tuple(db.execute("SELECT * FROM journal_input ORDER BY stream, seq LIMIT ?", (seed,)))
        count, streams, other = db.execute(
            """SELECT count(*), count(DISTINCT stream),
                      count(*) FILTER (WHERE event_type IS NOT 'CandleClosed' OR quality IS NOT 'Demo'
                                       OR revision <> 1 OR finality IS NOT 2)
               FROM journal_input"""
        ).fetchone()
        if len(prefix) != seed or streams != 1 or other:
            raise AssertionError("Client upgrade changed owner inputs or activated a different plan")
        return (schema, versions, prefix), count


def check(adb):
    if subprocess.check_output([*adb, "shell", "getprop", "ro.kernel.qemu"], timeout=10).strip() != b"1":
        raise ValueError("This upgrade fixture requires a test emulator")
    token = secrets.token_urlsafe(36)
    with TemporaryDirectory() as folder:
        path = Path(folder).resolve() / "owner.db"
        with serve(path, token, ticking=False) as (port, initial):
            if initial != read(port, token, "snapshot") or initial["seq"] != "260":
                raise AssertionError("Unexpected demo publication")
        original, seed = database(path, int(initial["seq"]))
        with serve(path, token, ticking=True) as (port, pinned):
            def cursor():
                snapshot = read(port, token, "snapshot")
                if snapshot["config_revision"] != initial["config_revision"]:
                    raise AssertionError("Remote configuration changed")
                return int(snapshot["seq"])

            if pinned != initial:
                raise AssertionError("Reopened owner differs from the original publication")
            before = cursor()
            old, new = upgrade(adb)
            installed = cursor()
            with version_peer(pinned, token) as peer, tunnel(adb, peer.server_port) as device_port:
                with owner_test(adb, TEST, token) as (start, expect):
                    start(device_port)
                    expect("version")
                    gap = cursor()
                    peer.version = 2
                    expect("compatible")
                    recovered = cursor()
                    prior = peer.reads
                    peer.version = 1
                if peer.reads < prior + 2:
                    raise AssertionError("Expected both resync and a subsequent compatible read")
            after = cursor()
            if not before < installed <= gap < recovered < after:
                raise AssertionError(f"Owner clock stopped: {before, installed, gap, recovered, after}")
        retained, rows = database(path, seed)
        if original != retained or rows < after:
            raise AssertionError("Owner migration, input mutation or lost durable progress")
        with serve(path, token, ticking=False) as (port, final):
            if int(final["seq"]) != rows or not read(port, token, "alerts")["alerts"]:
                raise AssertionError("Owner restart lost committed closes or pending alerts")
        print(f"Android {old} -> {new}, API 1 -> 2 -> 1; cursor before/install/gap/recovery/exit "
              f"{before}/{installed}/{gap}/{recovered}/{after}; schema and {seed} inputs unchanged, "
              f"{rows} recovered with alerts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("-s", "--serial", required=True)
    options = parser.parse_args()
    check([options.adb, "-s", options.serial])
