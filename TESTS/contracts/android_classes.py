"""Round 8, AND-01/03: inspect actual Kotlin/JVM dependencies and JUnit 4 descriptors.

Run after :app:assembleDebugAndroidTest. Requires the build JDK (17).
"""
import os
from pathlib import Path
import re
import subprocess

CLASSES = Path(__file__).resolve().parents[2] / "app/build/tmp/kotlin-classes"
APP = "com.boogy777.terminal."
FFI = "uniffi.terminal_ffi."
VIEW_TYPES = {
    "BarV2", "PointV2", "BriefV1", "ReviewedSeriesV1", "ObservationV1", "ObservationKindV1", "RangePositionV1",
    "BiasV1", "RemoteSnapshotV1", "SnapshotBindingV1", "SnapshotQualityV1", "SnapshotReadingV1",
    "SnapshotReadingReasonV1", "WorkspaceV1", "WorkspaceTabV1", "WorkspaceWidgetV1",
    "PendingAlertsV1", "OwnerAlertV1",
    "PositionSeriesV1", "PositionPointV1", "PositionSideV1", "ChartStyleV1",
}
ADAPTERS = {APP + name for name in (
    "MarketData", "MarketDataKt", "OwnerClient", "OwnerClientKt", "ReviewBridge",
    "TerminalRepository", "TerminalRepositoryKt", "WorkspaceStore", "WorkspaceStoreKt",
    "DailyStore", "DailyStoreKt", "DailyCheckpoints", "DailyRecovery",
    "PositionRepository", "PositionRepositoryKt", "PositionDataKt",
    "NativeLoads", "LoadAdmission", "LoadAdmissionKt",
)}
TRANSPORT = ("java.net.", "okhttp3.", "android.database.", "androidx.sqlite.", "java.sql.",
             "com.sun.jna.")


def jdk(tool, *args):
    executable = Path(os.environ["JAVA_HOME"]) / "bin" / tool if "JAVA_HOME" in os.environ else tool
    return subprocess.check_output([executable, "-J-Duser.language=en", *args],
                                   encoding="utf-8", errors="replace")


def compose_edges(classes):
    output = jdk("jdeps", "--ignore-missing-deps", "-verbose:class", "-filter:none", classes)
    edges = re.findall(r"^\s*(\S+)\s+->\s+(\S+)", output, re.MULTILINE)
    # Include handlers compiled into a separate nested class even if they do not
    # receive the hidden Composer argument themselves.
    screens = {source.partition("$")[0] for source, target in edges
               if target == "androidx.compose.runtime.Composer"}
    if not screens:
        raise ValueError(f"{classes}: no compiled Compose entry points")
    problems = []
    for source, target in edges:
        if source.partition("$")[0] not in screens:
            continue
        outer = target.partition("$")[0]
        if (outer in ADAPTERS or outer.startswith(TRANSPORT) or
                outer.startswith(FFI) and outer.removeprefix(FFI) not in VIEW_TYPES):
            problems.append(f"Compose must use a ViewModel: {source} -> {target}")
    return len(screens), problems


def junit_methods(classes):
    # Kotlin expression bodies can infer a non-void return from the last assertion.
    names = [str(path.relative_to(classes).with_suffix("")).replace(os.sep, ".")
             for path in classes.rglob("*.class") if b"Lorg/junit/Test;" in path.read_bytes()]
    count = 0
    problems = []
    for start in range(0, len(names), 50):
        output = jdk("javap", "-p", "-v", "-classpath", classes, *names[start:start + 50])
        for line in output.splitlines():
            if line.startswith("Classfile "):
                owner = line.removeprefix("Classfile ")
            elif re.match(r"^  \S", line):
                declaration = line.strip()
            elif line.startswith("    descriptor: "):
                descriptor = line.split()[-1]
            elif line.strip().removesuffix("(") == "org.junit.Test":
                count += 1
                if (descriptor != "()V" or not declaration.startswith("public ") or
                        " static " in declaration):
                    problems.append(f"{owner}: JUnit 4 requires public instance ()V, got "
                                    f"{declaration} {descriptor}")
    if not count:
        raise ValueError(f"{classes}: no compiled @Test methods")
    return count, problems


if __name__ == "__main__":
    renderers, dependencies = compose_edges(CLASSES / "debug")
    tests, signatures = junit_methods(CLASSES / "debugAndroidTest")
    if dependencies or signatures:
        raise SystemExit("\n".join(sorted(set(dependencies + signatures))))
    print(f"Android boundaries OK: {renderers} Compose class families, {tests} JUnit methods")
