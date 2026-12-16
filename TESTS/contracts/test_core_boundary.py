"""Negative controls run real Cargo resolution, offline and outside the app workspace."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from core_boundary import ferrochart_profile_violations, graph, unregistered_manifests, violations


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

    def ferrochart_fixture(self, *, core_options='version="=0.8.0",default-features=false',
                           indicators_options='version="=0.8.0"', kind="dependencies"):
        # Local sources emulate registry crates so the fixture works fully offline.
        self.package("ferrochart-core", '[features]\ndefault=[]\nextra=[]',
                     external=True, version="0.8.0")
        self.package("ferrochart-indicators", external=True, version="0.8.0")
        self.package("analytics", f'[{kind}]\n'
                     'core_alias={package="ferrochart-core",path="../../external/ferrochart-core",'
                     f'{core_options}}}\n'
                     'indicators_alias={package="ferrochart-indicators",path="../../external/ferrochart-indicators",'
                     f'{indicators_options}}}')

    def check_ferrochart_profile(self):
        return list(ferrochart_profile_violations(graph(self.root / "Cargo.toml", locked=False)))

    def test_ferrochart_accepts_aliases_and_unified_extra_features(self):
        self.ferrochart_fixture()
        self.package("storage", '[dependencies]\n'
                     'core={package="ferrochart-core",path="../../external/ferrochart-core",features=["extra"]}')
        self.assertEqual(self.check_ferrochart_profile(), [])

    def test_ferrochart_requires_exact_declarations_and_core_default_features_disabled(self):
        for options, message in [
            ('version="0.8.0",default-features=false', "pinned to =0.8.0"),
            ('version="=0.8.0"', "must disable ferrochart-core default features"),
        ]:
            with self.subTest(options=options):
                self.ferrochart_fixture(core_options=options)
                self.assertTrue(any(message in issue for issue in self.check_ferrochart_profile()))
        self.ferrochart_fixture(indicators_options='version="0.8.0"')
        self.assertIn("normal ferrochart-indicators dependency pinned to =0.8.0",
                      "\n".join(self.check_ferrochart_profile()))

    def test_ferrochart_requires_normal_direct_edges(self):
        for kind in ["build-dependencies", "dev-dependencies"]:
            with self.subTest(kind=kind):
                self.ferrochart_fixture(kind=kind)
                issues = "\n".join(self.check_ferrochart_profile())
                for name in ("ferrochart-core", "ferrochart-indicators"):
                    self.assertIn(f"normal direct dependency on {name}", issues)

    def test_ferrochart_rejects_additional_version_behind_alias(self):
        for name in ("ferrochart-core", "ferrochart-indicators"):
            with self.subTest(name=name):
                self.ferrochart_fixture()
                self.package(name, external=True, version="0.7.0", directory="old-version")
                self.package("storage", '[dependencies]\n'
                             f'old={{package="{name}",path="../../external/old-version"}}')
                issues = "\n".join(self.check_ferrochart_profile())
                self.assertIn(f"expected exactly one {name} 0.8.0", issues)
                self.assertIn("0.7.0", issues)
                self.assertIn("0.8.0", issues)

    def test_ferrochart_rejects_target_specific_only_dependencies(self):
        self.ferrochart_fixture(kind="target.'cfg(windows)'.dependencies")
        issues = "\n".join(self.check_ferrochart_profile())
        for name in ("ferrochart-core", "ferrochart-indicators"):
            self.assertIn(f"unconditional normal {name} dependency", issues)
            self.assertIn(f"normal direct dependency on {name}", issues)

    def test_ferrochart_rejects_yata_even_behind_an_alias(self):
        self.ferrochart_fixture()
        self.package("yata", external=True, version="0.7.0")
        self.package("storage", '[dependencies]\nold={package="yata",path="../../external/yata"}')
        self.assertIn("forbidden Yata package", "\n".join(self.check_ferrochart_profile()))

    def test_ferrochart_checks_daemon_closure_not_workspace_feature_union(self):
        self.ferrochart_fixture()
        self.package("ferrochart-render-cpu", external=True, version="0.8.0")
        self.package("fontdb", external=True)
        self.package("storage", '[dependencies]\nrender={package="ferrochart-render-cpu",'
                     'path="../../external/ferrochart-render-cpu"}')
        self.package("daemon", '[dependencies]\nterminal-analytics={path="../terminal-analytics"}')
        self.assertEqual(self.check_ferrochart_profile(), [])
        self.package("daemon", '[dependencies]\nterminal-analytics={path="../terminal-analytics"}\n'
                     'render={package="ferrochart-render-cpu",path="../../external/ferrochart-render-cpu"}\n'
                     'fontdb={path="../../external/fontdb"}')
        issues = "\n".join(self.check_ferrochart_profile())
        self.assertIn("render/font package ferrochart-render-cpu", issues)
        self.assertIn("render/font package fontdb", issues)

    def test_ferrochart_checks_unified_transitive_features_against_daemon_tree(self):
        self.ferrochart_fixture()
        self.package("ferrochart-render-cpu", external=True, version="0.8.0")
        self.package("ferrochart-core", '[dependencies]\n'
                     'render={package="ferrochart-render-cpu",path="../ferrochart-render-cpu",optional=true}\n'
                     '[features]\ndefault=[]\nextra=[]', external=True, version="0.8.0")
        self.package("storage", '[dependencies]\n'
                     'core={package="ferrochart-core",path="../../external/ferrochart-core",features=["render"]}')
        self.package("daemon", '[dependencies]\nterminal-analytics={path="../terminal-analytics"}')
        self.assertEqual(self.check_ferrochart_profile(), [])
        self.package("daemon", '[dependencies]\nterminal-analytics={path="../terminal-analytics"}\n'
                     'core={package="ferrochart-core",path="../../external/ferrochart-core",features=["render"]}')
        self.assertIn("render/font package ferrochart-render-cpu",
                      "\n".join(self.check_ferrochart_profile()))

    def test_ferrochart_rejects_nonobvious_font_and_render_packages(self):
        self.ferrochart_fixture()
        self.package("ab_glyph", external=True)
        self.package("tiny-skia", external=True)
        self.package("daemon", '[target.\'cfg(windows)\'.dependencies]\n'
                     'ab_glyph={path="../../external/ab_glyph"}\n'
                     'tiny-skia={path="../../external/tiny-skia"}')
        issues = "\n".join(self.check_ferrochart_profile())
        self.assertIn("render/font package ab_glyph", issues)
        self.assertIn("render/font package tiny-skia", issues)

    def test_ferrochart_requires_resolved_metadata(self):
        self.assertEqual(list(ferrochart_profile_violations({"resolve": None})),
                         ["FerroChart profile requires resolved Cargo metadata"])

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
