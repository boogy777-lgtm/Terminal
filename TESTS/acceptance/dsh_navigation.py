"""UI-ROUTE acceptance, round 12: daemon + pinned DSH 0.2.2-rc.5 + GPUI.

Run from the workspace with `python TESTS/acceptance/dsh_navigation.py`.
Requires Python >=3.11, already-built dsh_daemon.DAEMON and dsh_daemon.DESKTOP
(with GUI), Node >=24.9 and npm-ci-installed adapters/dsh-host dependencies,
and a working graphical desktop session. --daemon and --desktop select other
binary paths. No real model credentials or network are needed.
"""
import argparse
import http.client
import json
import os
import queue
import re
import secrets
import signal
import subprocess
import sys
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory

from dsh_daemon import DAEMON, DESKTOP, ROOT


class HarnessError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise HarnessError(message)


def clean_environment():
    # Never inherit ambient runtime credentials, model credentials, or Node hooks.
    blocked = ("TERMINAL_", "DSH_", "DEEPSEEK_", "OPENAI_", "ANTHROPIC_")
    words = ("API_KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL")
    return {
        key: value for key, value in os.environ.items()
        if not key.upper().startswith(blocked)
        and not any(word in key.upper() for word in words)
        and key.upper() not in {
            "NODE_OPTIONS", "NODE_PATH", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
        }
    }


def stop(process, *, tree=False):
    if process is None:
        return
    failure = None
    try:
        if process.poll() is None:
            if os.name == "nt" and tree:
                # Only the Node runner has descendants; the daemon directly owns SQLite.
                subprocess.run(["taskkill", "/PID", str(process.pid), "/T", "/F"],
                               env=clean_environment(), stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, check=True, timeout=5)
            elif os.name == "nt":
                process.kill()
            else:
                os.killpg(process.pid, signal.SIGKILL)
    except Exception as error:
        failure = error
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired as error:
        if failure is not None:
            failure.add_note("Child also failed to exit before its deadline")
            raise failure from error
        raise HarnessError("A child process did not stop") from error
    if failure is not None:
        raise failure


def error_kind(error):
    """Report local failure type without exposing paths, tokens or child output."""
    code = getattr(error, "winerror", None)
    return type(error).__name__ + (f", WinError {code}" if code is not None else "")


@contextmanager
def temporary_store():
    directory = TemporaryDirectory(prefix="terminal-ui-route-")
    try:
        yield directory.name
    finally:
        primary = sys.exception()
        try:
            directory.cleanup()
        except Exception as error:
            message = f"Temporary database cleanup failed ({error_kind(error)})"
            if primary is None:
                raise HarnessError(message) from error
            primary.add_note(message)


def spawn(command, **kwargs):
    if os.name == "nt":
        kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        kwargs["start_new_session"] = True
    return subprocess.Popen(command, **kwargs)


def first_line(stream):
    """Drain after the first line so child pipes cannot block."""
    result = queue.Queue(maxsize=1)

    def read():
        line = stream.readline()
        result.put(line)
        for _ in stream:
            pass

    thread = threading.Thread(target=read, daemon=True)
    thread.start()
    return result, thread


def take_line(lines, process, timeout, failure):
    deadline = time.monotonic() + timeout
    while True:
        remaining = deadline - time.monotonic()
        require(remaining > 0, failure)
        try:
            line = lines.get(timeout=min(remaining, 0.1))
            require(bool(line), failure)
            return line
        except queue.Empty:
            require(process.poll() is None, failure)


def exchange(port, token, method, path, body=None, timeout=4, expected_status=200):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        headers = {"Authorization": f"Bearer {token}", "Accept": "application/json"}
        if body is not None:
            body = json.dumps(body, separators=(",", ":")).encode("ascii")
            headers["Content-Type"] = "application/json"
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        data = response.read(65537)
        require(response.status == expected_status and len(data) <= 65536,
                f"Daemon response rejected: expected HTTP {expected_status}, got {response.status}")
        if expected_status != 200:
            return None
        return json.loads(data)
    finally:
        connection.close()


def wait_body(runtime, client):
    return {"runtime": runtime, "workspace": "remote.snapshot", "client": client}


def await_waiter(port, token, runtime, client, desktop):
    # A full wait gets IDLE if this probe arrived first, or BUSY if GPUI's
    # independently authenticated long-poll is already installed. Never cancel
    # a probe early: a still-installed probe could otherwise produce false BUSY.
    deadline = time.monotonic() + 10
    exited = threading.Event()
    threading.Thread(target=lambda: (desktop.wait(), exited.set()), daemon=True).start()
    while time.monotonic() < deadline:
        require(not exited.is_set(), "GPUI exited before its waiter became ready")
        reply = exchange(port, token, "POST", "/v1/ui/wait", wait_body(runtime, client))
        if reply == {"status": "BUSY"}:
            return
        require(reply == {"status": "IDLE"}, "Unexpected waiter readiness response")
        # If our probe owned the slot, wait for a possible desktop exit while
        # letting its BUSY backoff expire before probing the slot again.
        require(not exited.wait(0.2), "GPUI exited before its waiter became ready")
    raise HarnessError("GPUI waiter readiness deadline expired")


def await_no_waiter(port, token, runtime, client):
    deadline = time.monotonic() + 8
    retry = threading.Event()
    while time.monotonic() < deadline:
        reply = exchange(port, token, "POST", "/v1/ui/wait", wait_body(runtime, client))
        if reply == {"status": "IDLE"}:
            return
        require(reply == {"status": "BUSY"}, "Unexpected waiter cleanup response")
        # BUSY is immediate: bound probe frequency while the closed socket is reaped.
        retry.wait(0.05)
    raise HarnessError("Disconnected GPUI waiter was not removed")


class Barrier(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.arrived = threading.Event()
        self.release = threading.Event()
        super().__init__(("127.0.0.1", 0), BarrierHandler)
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)
        self.thread.start()

    def close(self):
        self.release.set()
        self.shutdown()
        self.server_close()
        self.thread.join(timeout=3)
        require(not self.thread.is_alive(), "Barrier server did not stop")

    def handle_error(self, _request, _client_address):
        # A timed-out Node side can disconnect; never forward server diagnostics.
        pass


class BarrierHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/ready":
            self.send_response(404)
        else:
            self.server.arrived.set()
            self.send_response(204 if self.server.release.wait(15) else 503)
        self.end_headers()

    def log_message(self, *_args):
        pass


def start_dsh(env, request_id, expected, barrier=None):
    child_env = dict(env, TERMINAL_DSH_UI_USE_DAEMON="1",
                     TERMINAL_DSH_UI_EXPECT_STATUS=expected,
                     TERMINAL_DSH_UI_REQUEST_ID=request_id)
    if barrier is not None:
        child_env["TERMINAL_DSH_UI_BARRIER_URL"] = (
            f"http://127.0.0.1:{barrier.server_port}/ready"
        )
    return spawn(
        ["node", "--test", "--test-name-pattern=ui_open",
         "adapters/dsh-bundle/run.test.ts"],
        cwd=ROOT, env=child_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )


def wait_success(process, timeout, stage):
    try:
        code = process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        raise HarnessError(f"{stage} timed out") from None
    require(code == 0, f"{stage} failed")


def check_snapshot(port, read_token, expected):
    snapshot = exchange(port, read_token, "GET", "/v1/snapshot")
    require(snapshot == expected, "Stationary daemon snapshot changed")


def run(daemon_binary=DAEMON, desktop_binary=DESKTOP):
    require(daemon_binary.is_file() and desktop_binary.is_file(),
            "Build the daemon and GUI desktop binaries first")
    env = clean_environment()
    env["NO_PROXY"] = "127.0.0.1"
    read_token, open_token, client_token = [secrets.token_hex(32) for _ in range(3)]
    require(len({read_token, open_token, client_token}) == 3, "Token generation failed")
    runtime, client = "acceptance-runtime", "acceptance-client"
    daemon = desktop = dsh = None
    barrier = None
    drains = []
    stage = "daemon startup"
    with temporary_store() as directory:
        daemon_env = dict(env, TERMINAL_READ_TOKEN=read_token, TERMINAL_UI_RUNTIME=runtime,
                          TERMINAL_UI_CLIENTS=json.dumps({client: client_token}),
                          TERMINAL_UI_OPEN_TOKEN=open_token)
        try:
            daemon = spawn(
                [daemon_binary, "--store", Path(directory) / "demo.db", "--serve", "0"],
                cwd=ROOT, env=daemon_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, encoding="utf-8", errors="replace",
            )
            stdout, stdout_thread = first_line(daemon.stdout)
            drains.append((daemon.stdout, stdout_thread))
            stderr, stderr_thread = first_line(daemon.stderr)
            drains.append((daemon.stderr, stderr_thread))
            snapshot = json.loads(take_line(stdout, daemon, 20, "Daemon snapshot startup failed"))
            endpoint_line = take_line(stderr, daemon, 20, "Daemon endpoint startup failed").strip()
            match = re.fullmatch(r"Terminal read endpoint: http://127\.0\.0\.1:([1-9][0-9]{0,4})",
                                 endpoint_line)
            require(match is not None and int(match.group(1)) <= 65535, "Invalid daemon endpoint")
            port = int(match.group(1))
            endpoint = f"http://127.0.0.1:{port}"
            snapshot_id = snapshot.get("snapshot_id")
            require(isinstance(snapshot_id, str) and snapshot_id, "Invalid daemon snapshot")
            check_snapshot(port, read_token, snapshot)

            dsh_env = dict(env, TERMINAL_ENDPOINT=endpoint, TERMINAL_READ_TOKEN=read_token,
                           TERMINAL_UI_RUNTIME=runtime, TERMINAL_UI_CLIENT=client,
                           TERMINAL_UI_OPEN_TOKEN=open_token)
            desktop_env = dict(env, TERMINAL_ENDPOINT=endpoint, TERMINAL_READ_TOKEN=read_token,
                                TERMINAL_UI_RUNTIME=runtime, TERMINAL_UI_CLIENT=client,
                                TERMINAL_UI_CLIENT_TOKEN=client_token)

            stage = "capability authorization"
            probe = dict(wait_body(runtime, client), view="indicators", request_id="auth-probe")
            exchange(port, read_token, "POST", "/v1/ui/open", probe, expected_status=401)
            exchange(port, client_token, "POST", "/v1/ui/open", probe, expected_status=401)
            exchange(port, open_token, "POST", "/v1/ui/wait", wait_body(runtime, client),
                     expected_status=401)
            exchange(port, client_token, "POST", "/v1/ui/wait",
                     wait_body(runtime, "other-client"), expected_status=401)

            stage = "DSH no-client"
            no_client_id = "absent-" + secrets.token_hex(12)
            dsh = start_dsh(dsh_env, no_client_id, "NO_CLIENT")
            wait_success(dsh, 45, "DSH no-client case")
            dsh = None

            stage = "DSH dispatch and exact GPUI paint"
            barrier = Barrier()
            paint_id = "paint-" + secrets.token_hex(12)
            dsh = start_dsh(dsh_env, paint_id, "DISPATCHED", barrier)
            deadline = time.monotonic() + 20
            while not barrier.arrived.wait(0.1):
                require(dsh.poll() is None, "DSH exited before the model barrier")
                require(time.monotonic() < deadline, "DSH model barrier timed out")
            desktop = spawn(
                [desktop_binary, "--remote", "--smoke-ui"], cwd=ROOT, env=desktop_env,
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            )
            await_waiter(port, client_token, runtime, client, desktop)
            barrier.release.set()
            wait_success(dsh, 30, "DSH dispatch and replay")
            dsh = None
            try:
                output, _ = desktop.communicate(timeout=20)
            except subprocess.TimeoutExpired:
                raise HarnessError("GPUI paint timed out") from None
            require(desktop.returncode == 0, "GPUI paint process failed")
            require(len(output) <= 65536, "GPUI paint output exceeded limit")
            paint = json.loads(output)
            require(paint.get("request_id") == paint_id and paint.get("view") == "indicators"
                    and paint.get("snapshot_id") == snapshot_id, "GPUI paint receipt mismatch")
            desktop = None
            stage = "conflicting replay"
            conflict = dict(wait_body(runtime, client), view="source", request_id=paint_id)
            require(exchange(port, open_token, "POST", "/v1/ui/open", conflict)
                    == {"status": "CONFLICT"}, "Conflicting replay was not rejected")
            barrier.close()
            barrier = None

            # A second real window is killed while its long-poll is installed.
            stage = "GPUI disconnect"
            desktop = spawn(
                [desktop_binary, "--remote", "--smoke-ui"], cwd=ROOT, env=desktop_env,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            await_waiter(port, client_token, runtime, client, desktop)
            require(desktop.poll() is None, "GPUI exited before abrupt disconnect")
            stop(desktop)
            desktop = None
            await_no_waiter(port, client_token, runtime, client)
            check_snapshot(port, read_token, snapshot)
            disconnected_id = "disconnected-" + secrets.token_hex(12)
            require(len({no_client_id, paint_id, disconnected_id}) == 3, "Request ID generation failed")
            dsh = start_dsh(dsh_env, disconnected_id, "NO_CLIENT")
            wait_success(dsh, 45, "DSH post-disconnect no-client case")
            dsh = None
            check_snapshot(port, read_token, snapshot)
        except Exception as error:
            if isinstance(error, HarnessError):
                raise
            raise HarnessError(f"{stage}: unexpected {error_kind(error)}") from error
        finally:
            primary = sys.exception()
            failures = []
            if barrier is not None:
                try:
                    barrier.close()
                except Exception as error:
                    failures.append(f"barrier: {error_kind(error)}")
            for name, process in (("DSH", dsh), ("GPUI", desktop), ("daemon", daemon)):
                try:
                    stop(process, tree=name == "DSH")
                except Exception as error:
                    failures.append(f"{name}: {error_kind(error)}")
            for stream, thread in drains:
                try:
                    thread.join(timeout=5)
                    if thread.is_alive():
                        failures.append("daemon output drain did not stop")
                    else:
                        stream.close()
                except Exception as error:
                    failures.append(f"daemon output drain: {error_kind(error)}")
            if failures:
                message = "Child cleanup failed (" + "; ".join(failures) + ")"
                if primary is None:
                    raise HarnessError(message)
                primary.add_note(message)
    print("UI-ROUTE: no client, authorization, conflict, DSH dispatch/replay, exact GPUI paint, abrupt disconnect and continued reads passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, default=DAEMON)
    parser.add_argument("--desktop", type=Path, default=DESKTOP)
    args = parser.parse_args()
    try:
        run(args.daemon, args.desktop)
    except HarnessError as error:
        print(f"UI-ROUTE failed: {error}", file=sys.stderr)
        for note in getattr(error, "__notes__", ()):
            print(f"  {note}", file=sys.stderr)
        sys.exit(1)
    except Exception as error:
        # Do not print subprocess, HTTP, JSON, or environment diagnostics.
        print(f"UI-ROUTE failed: unexpected local {error_kind(error)}", file=sys.stderr)
        for note in getattr(error, "__notes__", ()):
            print(f"  {note}", file=sys.stderr)
        sys.exit(1)
