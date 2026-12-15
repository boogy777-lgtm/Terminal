"""Negative controls run real Cargo resolution, offline and outside the app workspace."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from core_boundary import graph, unregistered_manifests, violations, yata_profile_violations


class ArchitectureTest(unittest.TestCase):
    def setUp(self):
        project = TemporaryDirectory()
        self.addCleanup(project.cleanup)
        self.root = Path(project.name)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers=["crates/*"]\nexclude=["external"]\nresolver="2"\n',
            encoding="utf-8")
        self.package("domain")
        self.package("application", '[dependencies]\nbase={path="../terminal-domain",package="terminal-domain"}')

    def package(self, role, deps="", external=False, *, version="0.1.0", directory=None):
        name = role if external else "terminal-" + role
        dest = self.root / ("external" if external else "crates") / (directory or name)
        (dest / "src").mkdir(parents=True, exist_ok=True)
        (dest / "src/lib.rs").touch()
        (dest / "Cargo.toml").write_text(
            f'[package]\nname="{name}"\nversion="{version}"\nedition="2021"\n{deps}\n', encoding="utf-8")

    def check_graph(self):
        result = graph(self.root / "Cargo.toml", locked=False)
        return "\n".join([*violations(result), *unregistered_manifests(self.root, result)])

    def test_adapter_can_depend_inward_and_dev_edges_are_not_runtime_edges(self):
        self.package("storage", '[dependencies]\nterminal-application={path="../terminal-application"}')
        self.package("domain", '[dev-dependencies]\nterminal-storage={path="../terminal-storage"}')
        self.assertEqual(self.check_graph(), "")

    def test_optional_aliased_foreign_target_is_checked(self):
        self.package("ffi")
        self.package("domain", """[target.'cfg(target_os = "android")'.dependencies]
bridge = {package="terminal-ffi", path="../terminal-ffi", optional=true}""")
        self.assertIn('terminal-domain -[normal:cfg(target_os = "android")]-> terminal-ffi',
                      self.check_graph())

    def test_build_only_dependency_hidden_behind_wrapper(self):
        self.package("rusqlite", external=True)
        self.package("wrapper", '[build-dependencies]\ndb={package="rusqlite",path="../rusqlite"}',
                     external=True)
        self.package("domain", '[dependencies]\nwrapper={path="../../external/wrapper"}')
        self.assertIn("terminal-application -[normal]-> terminal-domain -[normal]-> wrapper "
                      "-[build]-> rusqlite", self.check_graph())

    def test_runtime_cannot_own_concrete_storage(self):
        self.package("storage")
        self.package("runtime", '[dependencies]\nterminal-storage={path="../terminal-storage"}')
        self.assertIn("forbidden direction: terminal-runtime -[normal]-> terminal-storage", self.check_graph())

    def test_new_package_must_be_classified(self):
        self.package("unreviewed")
        self.assertIn("unclassified workspace package terminal-unreviewed", self.check_graph())

    def test_library_path_cannot_bypass_the_guarded_source_tree(self):
        self.package("domain", '[lib]\npath="../../foreign.rs"')
        (self.root / "foreign.rs").touch()
        self.assertIn("unguarded core target: terminal-domain", self.check_graph())

    def test_hidden_build_script_cannot_inject_platform_code(self):
        (self.root / "crates/terminal-domain/build.rs").write_text("fn main() {}", encoding="utf-8")
        self.assertIn("unguarded core target: terminal-domain ['custom-build']", self.check_graph())

    def feature_fixture(self, features):
        # Local sources emulate registry crates so the fixture works fully offline.
        self.package("jni", external=True)
        self.package("serde", '[dependencies]\njni={path="../jni", optional=true}', external=True)
        self.package("storage", '[dependencies]\nserde={path="../../external/serde",features=["jni"]}')
        self.package("graph", '[dependencies]\nserde={path="../../external/serde",features='
                     + features + '}')
        metadata = graph(self.root / "Cargo.toml", locked=False)
        for pkg in metadata["packages"]:
            if pkg["name"] in {"jni", "serde"}:
                pkg["source"] = "registry+fixture"
        resolved = {p["id"]: p["name"] for p in metadata["packages"]}
        self.assertTrue(any(resolved[node["id"]] == "serde" and
                            any(resolved[d["pkg"]] == "jni" for d in node["deps"])
                            for node in metadata["resolve"]["nodes"]))
        return "\n".join(violations(metadata))

    def test_sibling_adapter_feature_does_not_pollute_graph(self):
        self.assertEqual(self.feature_fixture("[]"), "")

    def test_same_feature_selected_in_graph_is_rejected(self):
        self.assertIn("terminal-graph -[normal]-> serde -[normal]-> jni",
                      self.feature_fixture('["jni"]'))

    def yata_package(self, version="0.7.0", directory=None):
        self.package("yata", "[features]\ndefault=[]\nperiod_type_u32=[]\nunsafe_performance=[]",
                     external=True, version=version, directory=directory)

    def yata_fixture(self, *, features='["period_type_u32"]', version="0.7.0", kind="dependencies"):
        self.yata_package(version)
        self.package("analytics", f'[{kind}]\n'
                     'indicators={package="yata",path="../../external/yata",'
                     f'default-features=false,features={features}}}')

    def check_yata_profile(self):
        return list(yata_profile_violations(graph(self.root / "Cargo.toml", locked=False)))

    def test_yata_accepts_an_alias_to_the_required_normal_profile(self):
        self.yata_fixture()
        self.assertEqual(self.check_yata_profile(), [])

    def test_yata_rejects_features_unified_by_another_packages_alias(self):
        self.yata_fixture()
        for enabled, expected in [
            ('default-features=false,features=["unsafe_performance"]', "unsafe_performance"),
            ('default-features=true', "default"),
        ]:
            with self.subTest(feature=expected):
                self.package("storage", '[dependencies]\n'
                             'other_indicators={package="yata",path="../../external/yata",'
                             + enabled + '}')
                issues = self.check_yata_profile()
                self.assertEqual(len(issues), 1)
                self.assertIn(f"found {sorted([expected, 'period_type_u32'])}", issues[0])

    def test_yata_rejects_missing_period_feature(self):
        self.yata_fixture(features="[]")
        self.assertEqual(self.check_yata_profile(),
                         ["Yata profile: expected Yata features ['period_type_u32']; found []"])

    def test_yata_rejects_a_different_version_even_with_the_right_features(self):
        self.yata_fixture(version="0.8.0")
        issues = self.check_yata_profile()
        self.assertEqual(len(issues), 1)
        self.assertIn("expected Yata version 0.7.0; found 0.8.0", issues[0])

    def test_yata_rejects_a_second_resolved_package_behind_an_alias(self):
        self.yata_fixture()
        self.yata_package(version="0.6.0", directory="old-yata")
        self.package("storage", '[dependencies]\n'
                     'old_indicators={package="yata",path="../../external/old-yata",default-features=false}')
        issues = self.check_yata_profile()
        self.assertEqual(len(issues), 1)
        self.assertIn("expected exactly one resolved Yata package", issues[0])
        self.assertIn("yata 0.6.0", issues[0])
        self.assertIn("yata 0.7.0", issues[0])

    def test_yata_requires_a_normal_edge_from_analytics(self):
        for kind in ["build-dependencies", "dev-dependencies"]:
            with self.subTest(kind=kind):
                self.yata_fixture(kind=kind)
                self.assertEqual(self.check_yata_profile(), [
                    "Yata profile: terminal-analytics must have a normal dependency on the resolved Yata package"
                ])

    def test_orphan_adapter_is_not_silently_excluded(self):
        directory = self.root / "adapters/providers/new/private/helper"
        directory.mkdir(parents=True)
        (directory / "Cargo.toml").touch()
        self.assertIn("outside the architecture graph", self.check_graph())

    def test_isolated_desktop_cannot_link_the_mobile_facade_by_alias(self):
        self.package("ffi")
        directory = self.root / "apps/desktop"
        (directory / "src").mkdir(parents=True)
        (directory / "src/main.rs").touch()
        (directory / "Cargo.toml").write_text(
            '[workspace]\n[package]\nname="desktop"\nversion="1.0.0"\nedition="2021"\n'
            '[dependencies]\nbridge={package="terminal-ffi",path="../../crates/terminal-ffi"}\n',
            encoding="utf-8")
        self.assertIn("desktop must use Rust application ports: terminal-ffi", self.check_graph())


if __name__ == "__main__":
    unittest.main()
