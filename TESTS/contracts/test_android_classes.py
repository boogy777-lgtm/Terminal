"""Real Java class files exercise both guards without an Android SDK or Gradle."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from android_classes import compose_edges, jdk, junit_methods


class CompiledBoundaryTest(unittest.TestCase):
    def test_handler_dependencies_and_inferred_non_void_return_survive_compilation(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            sources = {
                "Composer": "package androidx.compose.runtime; public interface Composer {}",
                "PointV2": "package uniffi.terminal_ffi; public class PointV2 {}",
                "Terminal_ffiKt": "package uniffi.terminal_ffi; public class Terminal_ffiKt {}",
                "Test": """package org.junit;
                    @java.lang.annotation.Retention(java.lang.annotation.RetentionPolicy.RUNTIME)
                    public @interface Test {}""",
                "Screen": """package sample;
                    public class Screen {
                        void draw(androidx.compose.runtime.Composer c, uniffi.terminal_ffi.PointV2 p) {}
                        static class Handler {
                            java.net.Socket transport;
                            uniffi.terminal_ffi.Terminal_ffiKt bridge;
                        }
                        @org.junit.Test public void valid() {}
                        @org.junit.Test public Exception invalid() { return new Exception(); }
                    }
                    class Transport { java.net.Socket allowed; }""",
            }
            for name, text in sources.items():
                (root / f"{name}.java").write_text(text, encoding="utf-8")
            jdk("javac", "-d", root, *root.glob("*.java"))
            screens, issues = compose_edges(root)
            self.assertEqual(screens, 1)
            self.assertEqual(len(issues), 2, issues)
            self.assertTrue(all("Screen$Handler" in issue for issue in issues))
            tests, issues = junit_methods(root)
            self.assertEqual(tests, 2)
            self.assertEqual(len(issues), 1, issues)
            self.assertIn("invalid()", issues[0])
