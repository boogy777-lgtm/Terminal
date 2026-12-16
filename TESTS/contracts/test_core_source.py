"""Round 8, RULE-03/04: source complement to the resolved Cargo graph guard.

Run: python -m unittest discover -s TESTS/contracts -p test_core_source.py -v
This is a lexical contract, not Rust name resolution or macro expansion.
Only production src trees and their literal Rust includes are checked; test,
example, benchmark and build-script targets are not walked as entry points.
"""
import re
import unittest
from bisect import bisect_right
from pathlib import Path, PureWindowsPath
from tempfile import TemporaryDirectory
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[2]
PACKAGES = ("terminal-domain", "terminal-application", "terminal-graph", "terminal-analytics", "terminal-ema-spread", "terminal-input")
CLOCK_FREE_PACKAGES = {"terminal-domain", "terminal-graph", "terminal-analytics", "terminal-ema-spread", "terminal-input"}
TOKEN = re.compile(
    r"(?P<trivia>\s+|//[^\n]*)|(?P<block>/\*)|"
    r'(?P<raw>(?:br|cr|r)(?P<hash>#{0,255})")|'
    r'(?P<string>(?:b|c)?"(?:\\.|[^"\\])*")|'
    r"(?P<char>b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])')|"
    r"(?P<id>(?:r#)?[^\W\d]\w*)|(?P<punct>::|.)",
    re.DOTALL,
)
BLOCK_DELIMITER = re.compile(r"/\*|\*/")
ESCAPE = re.compile(r"\\(?:\n\s*|x([0-9a-fA-F]{2})|u\{([0-9a-fA-F_]+)\}|(.))", re.DOTALL)
PAIR = {"(": ")", "[": "]", "{": "}"}
INCLUDE = {"include", "include_str", "include_bytes"}
HOST_MODULES = {"env", "fs", "net", "os", "path", "process"}
STD_STREAMS = {"stdin", "stdout", "stderr", "Stdin", "Stdout", "Stderr", "StdinLock", "StdoutLock", "StderrLock"}


class Token(NamedTuple):
    kind: str
    text: str
    offset: int

    @property
    def name(self):
        return self.text.removeprefix("r#")


def tokens(source):
    pos = 0
    while pos < len(source):
        match = TOKEN.match(source, pos)
        kind, end = match.lastgroup, match.end()
        if kind == "block":
            depth = 1
            for delimiter in BLOCK_DELIMITER.finditer(source, end):
                depth += 1 if delimiter[0] == "/*" else -1
                if depth == 0:
                    end = delimiter.end()
                    break
            else:
                end = len(source)
        elif kind == "raw":
            terminator = '"' + match["hash"]
            stop = source.find(terminator, end)
            end = len(source) if stop == -1 else stop + len(terminator)
            kind = "literal" if match[0][0] != "r" else "raw"
        elif kind == "string" and match[0][0] != '"':
            kind = "literal"
        elif kind == "id":
            # \w does not cover combining marks in Rust identifiers.
            while end < len(source) and ("x" + source[end]).isidentifier():
                end += 1
        if kind not in {"trivia", "block"}:
            yield Token(kind, source[pos:end], pos)
        pos = end


def string_value(token):
    if token.kind == "raw":
        quote = token.text.index('"')
        return token.text[quote + 1:len(token.text) - quote]
    if token.kind != "string":
        return None

    def decode(match):
        ascii_hex, unicode_hex, escaped = match.groups()
        if ascii_hex or unicode_hex:
            return chr(int((ascii_hex or unicode_hex).replace("_", ""), 16))
        return {
            "0": "\0", "t": "\t", "n": "\n", "r": "\r", "\\": "\\", '"': '"', "'": "'",
        }.get(escaped, "")

    return ESCAPE.sub(decode, token.text[1:-1])


def group_ends(code):
    ends, stack = {}, []
    for i, token in enumerate(code):
        if token.text in PAIR:
            stack.append(i)
        elif stack and token.text == PAIR[code[stack[-1]].text]:
            ends[stack.pop()] = i
    return ends


def arguments(code, start, end, groups):
    while start < end:
        comma = start
        while comma < end and code[comma].text != ",":
            comma = groups.get(comma, comma) + 1
        yield start, comma
        start = comma + 1


def inspected_attributes(code, start, end, groups):
    """Unwrap only attribute grammar, not arbitrary strings or cfg predicates."""
    if start >= end:
        return
    name = code[start].name
    if name in {"link", "link_name", "path"} and (start + 1 == end or code[start + 1].text != "::"):
        yield name, code[start], code[start + 2] if start + 2 < end and code[start + 1].text == "=" else None
    elif name in {"cfg_attr", "unsafe"} and groups.get(start + 1) == end - 1:
        args = arguments(code, start + 2, end - 1, groups)
        if name == "cfg_attr":
            next(args, None)
        for left, right in args:
            yield from inspected_attributes(code, left, right, groups)


def use_branches(code, start, end, groups, prefix=()):
    """Yield the origin and local name of each grouped/aliased use leaf."""
    if start < end and code[start].text == "::":
        start += 1
    while start < end:
        token = code[start]
        if token.text == "{" and start in groups:
            for left, right in arguments(code, start + 1, groups[start], groups):
                yield from use_branches(code, left, right, groups, prefix)
            return
        if token.kind != "id" and token.text != "*":
            return
        if not prefix or token.text != "self":
            prefix += (token,)
        if start + 1 < end and code[start + 1].text == "::":
            start += 2
        else:
            alias = code[start + 2].name if start + 2 < end and code[start + 1].text == "as" else token.name
            yield prefix, alias
            return


def host_access(path, clock_free):
    if not path:
        return False
    first = path[0].name
    return (first in HOST_MODULES or first == "*" or
            clock_free and first == "time" and (len(path) == 1 or path[1].name != "Duration") or
            first == "io" and len(path) > 1 and path[1].name in STD_STREAMS)


def operators(source, clock_free=False):
    code = list(tokens(source))
    groups = group_ends(code)
    symbols = [token.text for token in code] + ["", "", "", ""]
    scopes, parent, import_ranges, imported = [], {0: None}, {}, []
    attributes, overrides, inline_chain = {}, {}, {0: ()}
    for i, word in enumerate(symbols[:len(code)]):
        if word != "#" or symbols[i + 1] not in {"[", "!"}:
            continue
        bracket = i + (2 if symbols[i + 1] == "!" else 1)
        if symbols[bracket] != "[" or bracket not in groups:
            continue
        attributes[i] = list(inspected_attributes(code, bracket + 1, groups[bracket], groups))
        paths = [value for name, _, value in attributes[i] if name == "path"]
        if not paths:
            continue
        after = groups[bracket] + 1
        while symbols[after:after + 2] == ["#", "["] and after + 1 in groups:
            after = groups[after + 1] + 1
        if symbols[after] == "pub":
            after += 1
            if symbols[after] == "(" and after in groups:
                after = groups[after] + 1
        if symbols[after] == "mod" and symbols[after + 2] == "{":
            unconditional, values = overrides.setdefault(after + 2, (False, []))
            values.extend(paths)
            overrides[after + 2] = (unconditional or symbols[bracket + 1] == "path", values)
    scope = 0
    for i, word in enumerate(symbols[:len(code)]):
        scopes.append(scope)
        if word == "{" and i in groups:
            inline_module = i >= 2 and symbols[i - 2] == "mod" and code[i - 1].kind == "id"
            parent[i + 1] = None if inline_module else scope
            chain = inline_chain[scope]
            if inline_module:
                required, paths = overrides.get(i, (False, ()))
                chain += ((code[i - 1].name, required, paths),)
            inline_chain[i + 1] = chain
            scope = i + 1
        elif word == "}" and scope and groups[scope - 1] == i:
            scope = scopes[scope - 1]
        elif word == "use" and (i == 0 or symbols[i - 1] not in {"<", "+"}):
            end = i + 1
            while end < len(code) and symbols[end] not in {";", "}", ")"}:
                end = groups.get(end, end) + 1
            if symbols[end] == ";":
                import_ranges[i] = end
                imported.extend((scope, path, alias) for path, alias in use_branches(code, i + 1, end, groups))
        elif word == "extern" and symbols[i + 1] == "crate" and i + 2 < len(code):
            alias = code[i + 4].name if symbols[i + 3] == "as" and i + 4 < len(code) else code[i + 2].name
            imported.append((scope, (code[i + 2],), alias))

    aliases = set()

    def std_root(scope, name):
        if name == "std":
            return True
        while scope is not None:
            if (scope, name) in aliases:
                return True
            scope = parent[scope]
        return False

    # First resolve root renames (including chained imports in any order).
    while True:
        roots = {(scope, alias) for scope, path, alias in imported
                 if len(path) == 1 and std_root(scope, path[0].name)}
        if roots <= aliases:
            break
        aliases.update(roots)
    include_aliases = {}
    for scope, path, alias in imported:
        if not std_root(scope, path[0].name):
            continue
        if host_access(path[1:], clock_free):
            yield path[1], "adapter-only standard-library import", None, ()
        elif len(path) == 2 and path[1].name in INCLUDE:
            include_aliases[scope, alias] = path[1].name

    def include_name(scope, name):
        while scope is not None:
            if (scope, name) in include_aliases:
                return include_aliases[scope, name]
            scope = parent[scope]
        return name if name in INCLUDE else None

    i = 0
    while i < len(code):
        token, word = code[i], symbols[i]
        if i in import_ranges:
            i = import_ranges[i] + 1
            continue
        if i in attributes:
            for name, operator, value in attributes[i]:
                yield operator, "#[path] reference" if name == "path" else "native link attribute", value, inline_chain[scopes[i]]
        elif word == "unsafe":
            yield token, "unsafe code", None, ()
        elif word == "extern" and i + 1 < len(code):
            after = code[i + 1]
            if (after.text in {"{", "fn"} or
                    after.kind in {"raw", "string"} and string_value(after) != "Rust"):
                yield token, "native extern ABI", None, ()
        elif symbols[i + 1] == "!" and i + 2 in groups:
            name = include_name(scopes[i], token.name)
            if name:
                end = groups[i + 2]
                value = code[i + 3] if end == i + 4 or end == i + 5 and symbols[i + 4] == "," else None
                yield token, name + "! reference", value, ()
        elif token.kind == "id" and std_root(scopes[i], token.name) and symbols[i + 1] == "::":
            # Do not mistake crate::std::fs for an external std path.
            qualifier = i >= 2 and symbols[i - 1] == "::" and code[i - 2].kind == "id"
            if not qualifier or symbols[i - 2] in {"as", "else", "in", "return", "yield"}:
                path = tuple(code[j] for j in (i + 2, i + 4)
                             if j < len(code) and (j == i + 2 or symbols[j - 1] == "::"))
                if host_access(path, clock_free):
                    yield token, "adapter-only standard-library path", None, ()
        i += 1


def linked(path):
    return path.is_symlink() or getattr(path, "is_junction", lambda: False)()


def reference(owner, directory, argument):
    path = string_value(argument) if argument else None
    if not path or "\0" in path:
        return None, "requires a nonempty literal relative path"
    windows = PureWindowsPath(path)
    if windows.drive or windows.root:
        return None, "nonportable absolute or drive-relative path"
    current = owner
    parts = (*directory.relative_to(owner).parts, *path.replace("\\", "/").split("/"))
    for part in parts:
        if part == "..":
            current = current.parent
        elif part not in {"", "."}:
            current /= part
        if not current.is_relative_to(owner):
            return None, f"path escapes owner {owner.name}"
        if linked(current):
            return None, f"path crosses linked source {current.relative_to(owner).as_posix()}"
    return current, None


def path_targets(owner, file, value, inline):
    bases = {file.parent}
    for n, (module, required, paths) in enumerate(inline):
        next_bases = set()
        for base in bases:
            if not required:
                if n == 0 and file.name not in {"lib.rs", "main.rs", "mod.rs"}:
                    next_bases.add(base / file.stem / module)
                else:
                    next_bases.add(base / module)
            for path in paths:
                target, error = reference(owner, base, path)
                if not error:
                    next_bases.add(target)
        bases = next_bases
    for base in sorted(bases):
        yield reference(owner, base, value)


def source_findings(owner, file, source):
    line_starts = [0] + [match.end() for match in re.finditer("\n", source)]
    for op, rule, value, inline in operators(source, clock_free=owner.name in CLOCK_FREE_PACKAGES):
        line = bisect_right(line_starts, op.offset)
        spot = f"{file.relative_to(owner.parent.parent).as_posix()}:{line}:{op.offset - line_starts[line - 1] + 1}"
        if not rule.endswith(" reference"):
            yield f"{spot}: {rule} ({op.text})", None
            continue
        for target, error in path_targets(owner, file, value, inline):
            if error:
                yield f"{spot}: {rule}: {error}", None
            elif rule in {"include! reference", "#[path] reference"} and target.is_file():
                yield None, target


def violations(root):
    for package in PACKAGES:
        crates = root / "crates"
        owner = crates / package
        src = owner / "src"
        library = src / "lib.rs"
        links = [path for path in (crates, owner, src, library) if linked(path)]
        if links or not library.is_file():
            path = links[0] if links else library
            reason = "linked production source" if links else "missing production source"
            yield f"{path.relative_to(root).as_posix()}: {reason}"
            continue
        seen, pending, directories = set(), [], [src]
        while directories:
            for path in sorted(directories.pop().iterdir()):
                if linked(path):
                    yield f"{path.relative_to(root).as_posix()}: linked production source"
                elif path.is_dir():
                    directories.append(path)
                elif path.is_file() and path.suffix == ".rs":
                    pending.append(path)
        while pending:
            path = pending.pop()
            if path in seen:
                continue
            seen.add(path)
            for finding, target in source_findings(owner, path, path.read_text(encoding="utf-8")):
                if finding:
                    yield finding
                elif target:
                    pending.append(target)


class PortableRustSourceTest(unittest.TestCase):
    def test_production_source_owns_its_code_and_leaves_io_to_adapters(self):
        self.assertEqual(list(violations(ROOT)), [])

    def test_path_native_unsafe_and_io_operators_report_the_source_location(self):
        owner = ROOT / "crates/terminal-domain"
        fixtures = (
            ('include!("/outside.rs");', "include! reference"),
            ('use std::include as load; load!("/outside.rs");', "include! reference"),
            (r'include_bytes!(r"C:\native\bin");', "nonportable absolute"),
            (r'include_str!("\x2foutside.txt");', "nonportable absolute"),
            ('include!(concat!(env!("OUT_DIR"), "/gen.rs"));', "literal relative path"),
            ('#[path = "../../adapter.rs"] mod foreign;', "path escapes owner"),
            ('#[cfg_attr(unix, path = "../../native.rs")] mod foreign;', "path escapes owner"),
            ('#[path = ".."] mod inner { #[path = "../native.rs"] mod foreign; }', "path escapes owner"),
            ('extern /* ABI */ r"C" { fn foreign(); }', "native extern ABI"),
            ('extern "system" fn foreign() {}', "native extern ABI"),
            ('extern { fn foreign(); }', "native extern ABI"),
            ('#[cfg_attr(unix, link(name = "native"))] extern "Rust" {}', "native link attribute"),
            ('#[unsafe(link_name = "native")] fn foreign() {}', "native link attribute"),
            ('unsafe { call() };', "unsafe code"),
            ('::std::net::TcpStream::connect(addr);', "standard-library path"),
            ('use ::std::{fmt, fs::{File as Reader}};', "standard-library import"),
            ('use {std as host}; use host as platform; platform::process::exit(1);', "standard-library path"),
            ('extern crate std as host; use host::{path::Path as FilePath};', "standard-library import"),
            ('use std::*; fs::read("name");', "standard-library import"),
            ('return ::std::io::stdout();', "standard-library path"),
            ('std::time::Instant::now();', "standard-library path"),
            ('::std::time::SystemTime::now();', "standard-library path"),
            ('use std::time::{Instant, SystemTime};', "standard-library import"),
            ('use std::{time::{Instant as Clock, SystemTime as WallClock}};', "standard-library import"),
            ('use {std as host}; use host as platform; use platform::time::Instant as Clock;',
             "standard-library import"),
            ('use std::time::{self as clock, Duration}; clock::Instant::now();', "standard-library import"),
            ('use std::time as clock; clock::SystemTime::now();', "standard-library import"),
            ('use std::time::*;', "standard-library import"),
        )
        for action, expected in fixtures:
            with self.subTest(action=action):
                findings = [line for line, _ in source_findings(owner, owner / "src/lib.rs", "\n  " + action) if line]
                self.assertTrue(any(expected in line for line in findings), findings)
                self.assertTrue(all(line.startswith("crates/terminal-domain/src/lib.rs:2:") for line in findings))
        self.assertEqual(list(source_findings(owner, owner / "src/lib.rs", "\n  unsafe {}")),
                         [("crates/terminal-domain/src/lib.rs:2:3: unsafe code (unsafe)", None)])
        findings = list(operators("use std::time::{Instant, SystemTime};", clock_free=True))
        self.assertEqual([token.name for token, _, _, _ in findings], ["time", "time"])

    def test_comments_literals_benign_traits_and_unrelated_paths_are_not_operators(self):
        source = r'''
            //! ```rust
            //! unsafe { std::fs::read("note") }
            //! ```
            /* /*! nested */ extern "C" { } */
            #[doc = r###"#[link_name = "ffi"] include!("C:/outside.rs");"###]
            fn path(link_name: char) { let _ = "' \" unsafe extern C"; }
            fn use_ports<'data>(reader: &'data dyn std::io::Read) {}
            fn characters() { let _ = ['"', '\'', '\u{1f601}']; let _ = b"std::fs";
                let _ = br##"std::net::TcpStream"##; let _ = cr"unsafe"; }
            unsafe_label();
            crate::std::fs::some_local_api();
            use std::{cmp::Ordering as StdOrdering, io::{Read, Write}};
            use std::time::Duration;
            use std::{time::Duration as Span};
            let _ = std::time::Duration::from_secs(1);
            let _ = Timing::Instant;
            crate::std::time::Instant::now();
            extern "Rust" { fn rust_bridge(); }
            fn first() { use std as host; host::fmt::Error; }
            fn second() { host::path::note(); }
        '''
        self.assertEqual(list(operators(source, clock_free=True)), [])

    def test_all_portable_packages_are_scanned(self):
        self.assertTrue({
            "terminal-domain", "terminal-application", "terminal-graph", "terminal-analytics", "terminal-ema-spread", "terminal-input",
        } <= set(PACKAGES))
        self.assertTrue({
            "terminal-domain", "terminal-graph", "terminal-analytics", "terminal-ema-spread", "terminal-input",
        } <= CLOCK_FREE_PACKAGES)
        self.assertNotIn("terminal-application", CLOCK_FREE_PACKAGES)
        with TemporaryDirectory() as location:
            root = Path(location)
            for package in PACKAGES:
                src = root / "crates" / package / "src"
                src.mkdir(parents=True)
                (src / "lib.rs").write_text(
                    "use std::time::Instant;\n"
                    "fn timing() { let _ = Instant::now(); let _ = std::time::Instant::now(); }\n"
                    "std::fs::read(\"name\");\nunsafe {}", encoding="utf-8")
            findings = list(violations(root))
            for package in PACKAGES:
                with self.subTest(package=package):
                    for rule in ("standard-library path", "unsafe code"):
                        self.assertTrue(any(f"crates/{package}/src/lib.rs:" in finding and rule in finding
                                            for finding in findings), findings)
                    clock_findings = [finding for finding in findings
                                      if f"crates/{package}/src/lib.rs:" in finding
                                      and "standard-library import" in finding]
                    self.assertEqual(bool(clock_findings), package in CLOCK_FREE_PACKAGES, findings)
                    clock_paths = [finding for finding in findings
                                   if f"crates/{package}/src/lib.rs:2:" in finding
                                   and "standard-library path" in finding]
                    self.assertEqual(bool(clock_paths), package in CLOCK_FREE_PACKAGES, findings)

    def test_reachable_local_code_and_symlinks_are_checked_benchmarks_are_not(self):
        with TemporaryDirectory() as location:
            root = Path(location)
            for package in PACKAGES:
                src = root / "crates" / package / "src"
                src.mkdir(parents=True)
                (src / "lib.rs").write_text("", encoding="utf-8")
            owner = root / "crates" / PACKAGES[0]
            (owner / "benches").mkdir()
            (owner / "src/inline").mkdir()
            (owner / "benches/profile.rs").write_text("unsafe {}", encoding="utf-8")
            (owner / "src/lib.rs").write_text(
                'include!(r"../shared.rs"); include_str!("../sample.txt");\n'
                'mod inline { #[path = "../../shared.rs"] mod shared; }', encoding="utf-8")
            (owner / "shared.rs").write_text("fn helper() {}", encoding="utf-8")
            (owner / "sample.txt").write_text("unsafe {} std::net::TcpStream", encoding="utf-8")
            self.assertEqual(list(violations(root)), [])
            (owner / "shared.rs").write_text("unsafe {}", encoding="utf-8")
            self.assertEqual(list(violations(root)), [
                "crates/terminal-domain/shared.rs:1:1: unsafe code (unsafe)",
            ])
            try:
                (owner / "src/linked.rs").symlink_to(owner / "shared.rs")
                (owner / "src/linked_dir").symlink_to(owner / "benches", target_is_directory=True)
            except OSError as error:
                self.skipTest(f"symlink creation unavailable: {error}")
            findings = list(violations(root))
            for entry in ("linked.rs", "linked_dir"):
                self.assertIn(f"crates/terminal-domain/src/{entry}: linked production source", findings)


if __name__ == "__main__":
    unittest.main()
