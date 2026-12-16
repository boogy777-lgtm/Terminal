"""AND-01/03: source-level check for direct UI -> transport/engine shortcuts.

This complements the resolved Rust dependency guard. It checks Kotlin import
and call sites, not the contents of comments, labels or example strings.
"""
import re
import unittest
from pathlib import Path

MAIN = Path(__file__).resolve().parents[2] / "app/src/main"
NON_CODE = re.compile(r'//[^\n]*|/\*.*?\*/|""".*?"""|"(?:\\.|[^"\\])*"', re.S)
RENDERER = re.compile(r"@(?:androidx\.compose\.runtime\.)?Composable\b|"
                      r"\bimport\s+androidx\.compose\.runtime\.Composable\b|"
                      r"\bandroidx\.compose\.(?:material3|foundation|ui)\.")
TRANSPORT = re.compile(r"\b(?:okhttp3|java\.net|android\.database|androidx\.sqlite|java\.sql)\.")
ENGINE = (r"(?:analyze\w*|(?:decode|encode)(?:Snapshot|Workspace|Alerts)V\d+|workspace(?:Widget|Spread|DemoBars)V\d+|"
          r"(?:renderChart|indicatorSteps|indicatorSeries)V\d+|"
          r"ReviewFacadeV\d+|MarketData|OwnerClient|ReviewBridge|TerminalRepository|WorkspaceStore|"
          r"DailyStore|DailyCheckpoints|DailyRecovery|PositionRepository|loadPositions|"
          r"NativeLoads|LoadAdmission|requestLoadV\d+|loadUsageV\d+|LoadTicketV\d+)")
CALL = re.compile(rf"\b{ENGINE}\s*(?:\(|\.)")
BRIDGE = re.compile(rf"^\s*import\s+[\w.]+\.{ENGINE}\b", re.M)


def shortcuts(text):
    source = NON_CODE.sub(lambda m: "\n" * m[0].count("\n"), text)
    if RENDERER.search(source):
        for pattern in (TRANSPORT, CALL, BRIDGE):
            for match in pattern.finditer(source):
                yield f"{source.count(chr(10), 0, match.start()) + 1}: {match[0]}"


class AndroidBoundaryTest(unittest.TestCase):
    def test_composables_read_models_instead_of_direct_transport_or_computation(self):
        files = list(MAIN.rglob("*.kt"))
        self.assertTrue(files, f"No Android sources under {MAIN}")
        errors = [f"{file.relative_to(MAIN)}:{finding}" for file in files
                  for finding in shortcuts(file.read_text(encoding="utf-8"))]
        self.assertFalse(errors, "Use a view model and repository:\n" + "\n".join(errors))

    def test_forbidden_shortcuts_including_aliases(self):
        for action in ("import okhttp3.Call as Exchange", "java.net.URL(endpoint)",
                       "import uniffi.terminal_ffi.analyzeReviewedV1 as run",
                       "MarketData().loadCatalog()", "OwnerClient(port, key).fetch()",
                       "decodeAlertsV1(bytes, snapshot)", "DailyStore(context).read(key, demo, day)",
                       "analyzeReviewedV1(source, bars, periods)",
                       "PositionRepository(scope, market)", "source.loadPositions(family, day)",
                       "import uniffi.terminal_ffi.requestLoadV1 as acquire",
                       "NativeLoads.run(type, key)", "loadUsageV1()",
                        "import uniffi.terminal_ffi.analyzePositionsV1 as positions",
                        "ReviewBridge.review(source, bars, periods)", "ReviewFacadeV1().subscribe()",
                        "import uniffi.terminal_ffi.workspaceWidgetV1 as widget",
                        "import uniffi.terminal_ffi.indicatorSeriesV1 as study",
                        "renderChartV1(points, style)", "indicatorStepsV1()",
                        "workspaceSpreadV1(periods, ema)", "workspaceDemoBarsV1(binding)",
                        "import uniffi.terminal_ffi.decodeSnapshotV1 as decode"):
            with self.subTest(action=action):
                self.assertTrue(list(shortcuts(action + "\n@Composable fun Card() {}")))

    def test_composable_and_facade_cannot_hide_behind_import_aliases(self):
        source = """import androidx.compose.runtime.Composable as Draw
        import com.boogy777.terminal.ReviewBridge as Engine
        @Draw fun Card() { Engine.review(source, bars, periods) }"""
        self.assertTrue(list(shortcuts(source)))

    def test_read_only_types_and_labels_are_allowed(self):
        source = '''import uniffi.terminal_ffi.PointV2
        @Composable fun Card(point: PointV2) {
            // MarketData()
            Text("java.net.URL is a label, not a call to analyze()")
        }'''
        self.assertEqual(list(shortcuts(source)), [])
