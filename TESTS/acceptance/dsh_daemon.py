"""AT-24/29/31, round 8: Rust daemon to DSH 0.2.2-rc.5 on Node >=24.9.

Run after `cargo build --locked -p terminal-daemon` and
`npm ci --ignore-scripts --prefix adapters/dsh-host` from the workspace. No account required.
With --desktop, build the desktop crate first; a GPUI-capable session is required.
"""
import argparse
import json
import os
import secrets
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
DAEMON = ROOT / "target/debug" / ("terminal-daemon.exe" if os.name == "nt" else "terminal-daemon")
DESKTOP = ROOT / "apps/desktop/target/debug" / (
    "terminal-desktop.exe" if os.name == "nt" else "terminal-desktop")
CLIENT_ABSENT_SECONDS = 0.5


def desktop_json(env, *args):
    output = subprocess.check_output(
        [DESKTOP, *args], env=env, cwd=ROOT, timeout=45, stderr=subprocess.PIPE
    )
    return json.loads(output)


def verify_desktop(expected, env):
    demo = desktop_json(env, "--snapshot")
    data = expected["data"]
    fields = {
        "date": expected["as_of"], "timeframe": data["timeframe"],
        "close": int(data["close"]), "series": data["series"],
        "seq": int(expected["seq"]), "config_revision": int(expected["config_revision"]),
        "available_at": int(expected["available_at"]),
        "atr": float(data["atr"]), "rsi": float(data["rsi"]),
        "periods": [item["period"] for item in data["ema"]],
        "ema": [float(item["value"]) for item in data["ema"]],
    }
    for key, value in fields.items():
        if demo[key] != value:
            raise AssertionError(f"Desktop {key} differs from the stationary daemon")
    receipt = desktop_json(env, "--remote", "--smoke")
    for key in ("snapshot_id", "seq", "config_revision"):
        if receipt[key] != expected[key]:
            raise AssertionError(f"GPUI remote {key} differs from the stationary daemon")
    with TemporaryDirectory() as folder:
        export = Path(folder) / "workspace.json"
        subprocess.run([DESKTOP, "--export-default-workspace", export], check=True,
                       env=env, cwd=ROOT, timeout=15, capture_output=True)
        asset = ROOT / "app/src/androidTest/assets/desktop-workspace.json"
        if json.loads(export.read_bytes()) != json.loads(asset.read_bytes()):
            raise AssertionError(f"Desktop export differs from {asset}")
        print("Desktop exporter matches the Android workspace fixture")
    print("GPUI local calculation and remote window agree with the daemon")


def cursor(snapshot, expected, stage):
    # A v2 snapshot ID ends with :<config_revision>:<seq>. Keep the entire
    # binding/revision prefix, including for the compact GPUI paint receipt.
    prefix = expected["snapshot_id"].rsplit(":", 1)[0]
    seq = snapshot["seq"]
    if (snapshot["config_revision"] != expected["config_revision"]
            or snapshot["snapshot_id"] != f"{prefix}:{seq}"):
        raise AssertionError(f"{stage}: snapshot binding or revision changed")
    return int(seq)


def check_owner(mode, desktop):
    with TemporaryDirectory() as folder:
        env = dict(os.environ, TERMINAL_READ_TOKEN=secrets.token_urlsafe(36))
        flags = ["--demo-tick-ms", "50"] if mode == "stream" else []
        server = subprocess.Popen(
            [DAEMON, "--store", Path(folder) / "test.db", "--serve", "0", *flags],
            cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8"
        )
        try:
            snapshot = server.stdout.readline()
            endpoint = server.stderr.readline().strip()
            if not snapshot or not endpoint.startswith("Terminal read endpoint: http://127.0.0.1:"):
                raise RuntimeError("daemon startup: expected a loopback listener")
            env.update(TERMINAL_ENDPOINT=endpoint.split(" ", 3)[-1], TERMINAL_DSH_USE_DAEMON=mode)

            def client():
                result = subprocess.check_output(
                    ["node", "adapters/dsh-client/smoke.ts"], env=env, cwd=ROOT, timeout=15,
                    stderr=subprocess.PIPE
                )
                return json.loads(result)

            expected = json.loads(snapshot)
            if expected.get("graph_version") != "2" or not expected.get("snapshot_id", "").startswith("v2:"):
                raise AssertionError("daemon did not publish the current graph identity")
            android_fixture = ROOT / "app/src/androidTest/assets/daemon-demo.json"
            if expected != json.loads(android_fixture.read_text(encoding="utf-8")):
                raise AssertionError(f"Android fixture diverges from headless replay: {android_fixture}")
            if mode != "stream":
                actual = client()
                if expected != actual:
                    raise AssertionError("TypeScript and Rust returned different v1 snapshots")
                if desktop:
                    verify_desktop(expected, env)
            elif desktop:
                before_gpui = cursor(client(), expected, "before GPUI")
                receipt = desktop_json(env, "--remote", "--smoke")
                painted = cursor(receipt, expected, "GPUI paint")
                time.sleep(CLIENT_ABSENT_SECONDS)
                after_gpui = cursor(client(), expected, "after GPUI exit")
                if not before_gpui <= painted < after_gpui:
                    raise AssertionError(
                        f"Expected before GPUI <= painted < after GPUI exit, "
                        f"got {before_gpui}, {painted}, {after_gpui}"
                    )
                print(f"Daemon cursor before GPUI / painted / after exit: "
                      f"{before_gpui} / {painted} / {after_gpui}")
            # Do not forward raw subprocess diagnostics that could contain credentials.
            subprocess.run(
                ["node", "--test", "adapters/dsh-bundle/run.test.ts"],
                cwd=ROOT, env=env, check=True, timeout=90, capture_output=True
            )
            if mode != "stream":
                if client()["snapshot_id"] != expected["snapshot_id"]:
                    raise AssertionError("closing DSH changed the owner's snapshot")
                print(f"Rust/TypeScript/DSH: {expected['seq']} events, same snapshot after client exit")
            elif desktop:
                after_dsh = cursor(client(), expected, "after DSH exit")
                # The bundle host, GPUI and the one-shot read have all exited.
                time.sleep(CLIENT_ABSENT_SECONDS)
                unattended = cursor(client(), expected, "after no clients")
                if not after_gpui <= after_dsh < unattended:
                    raise AssertionError(
                        f"Expected after GPUI <= after DSH < unattended, "
                        f"got {after_gpui}, {after_dsh}, {unattended}"
                    )
                print(f"Daemon cursor after DSH exit / no clients: {after_dsh} / {unattended}")
            else:
                print("DSH bundle host verified headless progression after DSH exit")
        finally:
            server.terminate()
            server.wait(timeout=10)
            server.stdout.close()
            server.stderr.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--desktop", action="store_true", help="also open the GPUI smoke window")
    args = parser.parse_args()
    for mode in ("1", "stream"):
        check_owner(mode, args.desktop)
