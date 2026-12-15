"""BOOTSTRAP-CERT, round 11: Android API 35, Python 3 stdlib, SDK build-tools 35.0.0.

Non-destructive to existing AVDs: requires a newly created, dedicated disposable
AVD and an empty package namespace. No activity is started and no uninstall occurs.
The disposable AVD is intentionally left with the bootstrap APK installed.

Create a new API 35 x86_64 AVD under target/r11-cert-<16 lowercase hex> with
ANDROID_AVD_HOME set to that directory. Its name must equal the directory name;
its .ini must point to the .avd directory there. Before starting it on a free
emulator port, write disposable.txt containing the name and emulator-PORT on
separate lines. Never copy an existing AVD or its userdata. Once booted, run:
    python TESTS/acceptance/android_bootstrap.py --serial emulator-PORT \
        --avd-home target/r11-cert-<16 lowercase hex> --sdk <Android SDK>
The one-shot claim persists even on failure after installation begins.
"""

import argparse
import hashlib
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGE = "com.boogy777.terminal"
URL = "https://github.com/boogy777-lgtm/Terminal/releases/download/v1.0.0/app-debug.apk"
BOOT_HASH = "8610baa2882bfc46d89722984b8a6e039be650f92e1b447d942e041b5eca0573"
BOOT_CERT = "c7dd070a1ece88a3194ffdad28f51b941a42d37361e2b272c6415caf83856d98"
CANDIDATE = ROOT / "app/build/outputs/apk/debug/app-debug.apk"


def run(args, timeout=30):
    result = subprocess.run([str(x) for x in args], capture_output=True, timeout=timeout)
    text = (result.stdout + result.stderr).decode("utf-8", errors="replace")
    if result.returncode:
        raise RuntimeError(f"command failed ({result.returncode}): {args}\n{text}")
    return text.strip()


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def metadata(apk, tools):
    badging = run([tools / "aapt.exe", "dump", "badging", apk])
    match = re.search(r"^package: name='([^']+)' versionCode='([^']+)' versionName='([^']*)'",
                      badging, re.MULTILINE)
    if not match:
        raise ValueError(f"{apk}: missing Android package metadata")
    signature = run([tools / "apksigner.bat", "verify", "--print-certs", apk])
    certs = re.findall(r"^Signer #\d+ certificate SHA-256 digest: ([0-9a-fA-F]+)\r?$",
                       signature, re.MULTILINE)
    if len(certs) != 1:
        raise ValueError(f"{apk}: expected exactly one verified signer, got {certs}")
    return match.groups(), certs[0].lower()


def check(serial, home, sdk):
    home = home.resolve(strict=True)
    target = (ROOT / "target").resolve(strict=True)
    name = home.name
    if home.parent != target or not re.fullmatch(r"r11-cert-[0-9a-f]{16}", name):
        raise ValueError("AVD home must be a dedicated target/r11-cert-<16 hex> directory")
    if not re.fullmatch(r"emulator-(\d+)", serial) or serial == "emulator-5586":
        raise ValueError("an explicit disposable emulator serial other than emulator-5586 is required")
    marker = home / "disposable.txt"
    if marker.read_text(encoding="utf-8").splitlines() != [name, serial]:
        raise ValueError("disposable AVD identity marker does not match serial and directory")
    avd = (home / (name + ".avd")).resolve(strict=True)
    if avd.parent != home or not (avd / "config.ini").is_file():
        raise ValueError("missing isolated AVD configuration")
    ini = (home / (name + ".ini")).read_text(encoding="utf-8")
    paths = re.findall(r"^path=(.+)$", ini, re.MULTILINE)
    if len(paths) != 1 or Path(paths[0].strip()).resolve() != avd:
        raise ValueError("AVD registration does not point inside the disposable home")
    if (home / "bootstrap-claimed.txt").exists():
        raise ValueError("AVD was already claimed; create a fresh disposable AVD")

    adb = [sdk / "platform-tools/adb.exe", "-s", serial]
    device = lambda *args: run([*adb, *args])
    if device("get-state") != "device":
        raise ValueError("disposable emulator not online")
    if device("emu", "avd", "name").splitlines()[0].strip() != name:
        raise ValueError("running AVD identity does not match disposable marker")
    running_path = device("emu", "avd", "path").splitlines()[0].strip()
    if Path(running_path).resolve() != avd:
        raise ValueError("running AVD data path is not the isolated disposable AVD")
    if device("shell", "getprop", "ro.kernel.qemu") != "1":
        raise ValueError("target is not an Android emulator")
    if device("shell", "getprop", "ro.build.version.sdk") != "35":
        raise ValueError("expected API 35")
    if device("shell", "getprop", "sys.boot_completed") != "1":
        raise ValueError("emulator boot not complete")
    users = device("shell", "pm", "list", "users")
    if re.findall(r"UserInfo\{(\d+):", users) != ["0"]:
        raise ValueError(f"expected only the fresh system user: {users}")
    packages = device("shell", "pm", "list", "packages", "-u", "--user", "0")
    if f"package:{PACKAGE}" in packages.splitlines():
        raise ValueError("target package is or was present; refusing to alter an existing app")

    tools = sdk / "build-tools/35.0.0"
    boot = home / "v1.0.0-app-debug.apk"
    request = urllib.request.Request(URL, headers={"User-Agent": "terminal-bootstrap-cert-test"})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = response.read(10153)
    if len(data) != 10152 or hashlib.sha256(data).hexdigest() != BOOT_HASH:
        raise ValueError("public bootstrap bytes do not match pinned size and SHA-256")
    boot.write_bytes(data)
    old_meta, old_cert = metadata(boot, tools)
    new_meta, new_cert = metadata(CANDIDATE, tools)
    # Release tag v1.0.0 contains an APK whose manifest versionName is "1.0".
    if old_meta[0] != PACKAGE or old_meta[1:] != ("1", "1.0") or old_cert != BOOT_CERT:
        raise ValueError(f"unexpected bootstrap identity: {old_meta}, {old_cert}")
    if new_meta[0] != PACKAGE or new_meta[2] != "1.8.1":
        raise ValueError(f"unexpected candidate identity: {new_meta}")
    if int(new_meta[1]) <= int(old_meta[1]) or new_cert == old_cert:
        raise ValueError("candidate must be newer and independently signed")
    candidate_hash = digest(CANDIDATE)
    # Exclusive one-shot claim: a failed/interrupted run is never silently reused.
    with (home / "bootstrap-claimed.txt").open("x", encoding="utf-8") as claim:
        claim.write(f"{serial}\n{name}\n{BOOT_HASH}\n{candidate_hash}\n")
    print(f"AVD={name} serial={serial} API=35", flush=True)
    print(f"bootstrap={old_meta} sha256={BOOT_HASH} cert={old_cert}", flush=True)
    print(f"candidate={new_meta} sha256={candidate_hash} cert={new_cert}", flush=True)
    print(device("install", boot), flush=True)

    def installed_hash(filename):
        paths = device("shell", "pm", "path", PACKAGE).splitlines()
        if len(paths) != 1 or not re.fullmatch(r"package:/data/app/[A-Za-z0-9_./~+=-]+/base\.apk", paths[0]):
            raise ValueError(f"unexpected installed APK path: {paths}")
        out = home / filename
        with out.open("wb") as stream:
            result = subprocess.run([str(x) for x in [*adb, "exec-out", "cat", paths[0][8:]]],
                                    stdout=stream, stderr=subprocess.PIPE, timeout=30)
        if result.returncode:
            raise RuntimeError(f"could not read installed APK: {result.stderr!r}")
        return digest(out)

    before = installed_hash("installed-before.apk")
    if before != BOOT_HASH:
        raise AssertionError(f"installed bootstrap differs: {before}")
    result = subprocess.run([str(x) for x in [*adb, "install", "-r", CANDIDATE]],
                            capture_output=True, timeout=90)
    output = (result.stdout + result.stderr).decode("utf-8", errors="replace")
    if result.returncode == 0 or "INSTALL_FAILED_UPDATE_INCOMPATIBLE" not in output:
        raise AssertionError(f"expected INSTALL_FAILED_UPDATE_INCOMPATIBLE, got {result.returncode}: {output}")
    if digest(CANDIDATE) != candidate_hash:
        raise AssertionError("candidate APK changed during the test")
    after = installed_hash("installed-after.apk")
    if after != before:
        raise AssertionError(f"installed APK changed: before={before} after={after}")
    print(f"update rejected: {output.strip()}")
    print(f"PASS installed bytes before=after={after}; no activity started, no uninstall")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True, help="explicit empty disposable emulator serial")
    parser.add_argument("--avd-home", required=True, type=Path)
    parser.add_argument("--sdk", required=True, type=Path)
    args = parser.parse_args()
    try:
        check(args.serial, args.avd_home, args.sdk)
    except (OSError, ValueError, RuntimeError, AssertionError, subprocess.SubprocessError) as exc:
        print(f"FAIL {__file__}: {exc}\nrepro: {subprocess.list2cmdline(sys.argv)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
