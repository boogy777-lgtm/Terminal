"""Контракт docs/COVERAGE.md. Из корня: python -B TESTS/contracts/test_coverage.py"""

import re
import unittest
from collections import Counter
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
DOCS = ROOT / "docs"
SPEC = DOCS / "Trading_Terminal_Specification.md"
MATRIX = DOCS / "COVERAGE.md"
RECEIPTS = DOCS / "VALIDATION.md"
BLOCK = re.compile(r"^<pre>\n(.*?)\n</pre>$", re.MULTILINE | re.DOTALL)
REQUIREMENT = re.compile(r"^\*\*([^*]+?)\.\*\*(.*)$", re.MULTILINE)
SCENARIO = re.compile(r"^\|[ \t]*(AT-\d+)[ \t]*\|(.+)\|[ \t]*$", re.MULTILINE)


def phrases(text, size=12):
    words = re.findall(r"\w+", text.casefold())
    return {tuple(words[i : i + size]) for i in range(len(words) - size + 1)}


class CoverageTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = SPEC.read_text(encoding="utf-8-sig")
        cls.matrix = MATRIX.read_text(encoding="utf-8-sig")
        cls.requirements = REQUIREMENT.findall(spec)
        section = re.search(r"^## 16\..*?(?=^## |\Z)", spec, re.MULTILINE | re.DOTALL)
        cls.scenarios = SCENARIO.findall(section.group() if section else "")
        cls.tables = [
            [row.split("|") for row in block.replace("<br>", "\n").splitlines()]
            for block in BLOCK.findall(cls.matrix)
        ]
        cls.receipts = Counter(
            re.findall(r"^VALIDATION-(\d+)\|(?=\S)", RECEIPTS.read_text(encoding="utf-8-sig"), re.M)
        )

    def test_one_row_per_canonical_id_in_its_section(self):
        self.assertTrue(self.requirements, f"{SPEC.name}: не найдены требования")
        self.assertTrue(self.scenarios, f"{SPEC.name}: не найдены сценарии §16")
        self.assertEqual(
            [key for key, _ in self.scenarios],
            [f"AT-{n:02d}" for n in range(1, len(self.scenarios) + 1)],
            f"{SPEC.name}: нарушен порядок AT",
        )
        canonical = Counter(key for key, _ in self.requirements + self.scenarios)
        self.assertEqual([key for key, n in canonical.items() if n != 1], [], SPEC.name)
        self.assertEqual(len(self.tables), 2, f"{MATRIX.name}: нужны требования и AT")
        outside = re.findall(r"^\s*([\w-]+)\|", BLOCK.sub("", self.matrix), re.MULTILINE)
        self.assertEqual(outside, [], f"{MATRIX.name}: записи за пределами матрицы")
        for source, rows in zip((self.requirements, self.scenarios), self.tables):
            self.assertCountEqual([row[0] for row in rows], [key for key, _ in source], MATRIX.name)

    def test_classification_and_residual(self):
        for table in self.tables:
            for row in table:
                with self.subTest(file=MATRIX.name, key=row[0]):
                    self.assertEqual(len(row), 6, row)
                    self.assertEqual(row, [field.strip() for field in row if field.strip()])
                    _, status, risk, owner, proof, residual = row
                    self.assertIn(status, {"MET", "PART", "GAP", "EXT"})
                    self.assertIn(risk, {"S1", "S2", "S3"})
                    self.assertRegex(owner, r"^[a-z][a-z0-9_-]*$")
                    self.assertEqual(proof != "-", status in {"PART", "MET"}, proof)
                    if status == "MET":
                        self.assertEqual(residual, "-")
                    else:
                        self.assertRegex(residual, r"[А-Яа-яЁё]+ .*[\w]", "Нужен конкретный остаток")

    def test_evidence_resolves_and_met_has_receipt_and_anchor(self):
        for table in self.tables:
            for row in table:
                with self.subTest(file=MATRIX.name, key=row[0]):
                    self.assertEqual(len(row), 6, row)
                    _, status, _, _, proof, _ = row
                    if proof == "-" and status not in {"MET", "PART"}:
                        continue
                    kinds = set()
                    for ref in proof.split(","):
                        receipt = re.fullmatch(r"V(\d+)", ref)
                        if receipt:
                            self.assertEqual(self.receipts[receipt[1]], 1, f"{RECEIPTS.name}: {ref}")
                            kinds.add("receipt")
                        else:
                            self.check_anchor(ref)
                            kinds.add("anchor")
                    if status == "MET":
                        self.assertEqual(kinds, {"receipt", "anchor"}, proof)

    def check_anchor(self, ref):
        name, _, marker = ref.partition("#")
        self.assertRegex(name, r"^[\w./-]+\.(?:rs|kt|kts|toml|json|md|py|ts|yml|yaml)$")
        self.assertRegex(marker, r"^[\w.:-]{3,}$")
        path = (ROOT / name).resolve()
        self.assertTrue(path.is_relative_to(ROOT) and path.is_file(), ref)
        self.assertNotIn(path, {SPEC, MATRIX, RECEIPTS}, "Нужен независимый якорь")
        self.assertTrue(marker in path.read_text(encoding="utf-8-sig"), f"Не найден якорь {ref}")

    def test_matrix_does_not_repeat_specification_text(self):
        keys = {key for key, _ in self.requirements + self.scenarios}
        copies = REQUIREMENT.findall(self.matrix) + SCENARIO.findall(self.matrix)
        self.assertEqual([key for key, _ in copies if key in keys], [], MATRIX.name)
        index = phrases(self.matrix)
        for key, clause in self.requirements + self.scenarios:
            repeated = phrases(clause) & index
            self.assertFalse(repeated, f"{MATRIX.name}: {key} — укажите остаток вместо цитаты")

    def test_closure_packages_cover_canonical_ids_in_dependency_order(self):
        closure = DOCS / "CLOSURE.md"
        text = closure.read_text(encoding="utf-8-sig")
        external = re.findall(r"^\|[ \t]*(X\d+)[ \t]*\|", text, re.MULTILINE)
        self.assertEqual(len(external), len(set(external)), closure.name)
        rows = re.findall(r"^\|[ \t]*C\d{2}.*$", text, re.MULTILINE)
        self.assertTrue(rows, f"{closure.name}: нет пакетов")
        seen = set()
        requirements, scenarios = [], []

        def ids(field):
            self.assertTrue(field, f"{closure.name}: пустой список вместо —")
            return [] if field == "—" else field.split()

        for line in rows:
            with self.subTest(file=closure.name, row=line):
                self.assertTrue(line.endswith("|"), line)
                fields = [field.strip() for field in line[1:-1].split("|")]
                self.assertEqual(len(fields), 6, line)
                package, prerequisites, conditions, reqs, ats, result = fields
                self.assertRegex(package, r"^C\d{2}$")
                self.assertNotIn(package, seen)
                self.assertTrue(set(ids(prerequisites)) <= seen, line)
                self.assertTrue(set(ids(conditions)) <= set(external), line)
                reqs, ats = ids(reqs), ids(ats)
                self.assertTrue(reqs or ats, line)
                self.assertTrue(result and result != "—", line)
                requirements.extend(reqs)
                scenarios.extend(ats)
                seen.add(package)

        self.assertCountEqual(requirements, [key for key, _ in self.requirements], closure.name)
        self.assertCountEqual(scenarios, [key for key, _ in self.scenarios], closure.name)


if __name__ == "__main__":
    result = unittest.main(exit=False).result
    if not result.wasSuccessful():
        raise SystemExit(1)
    for label, rows in zip(("Requirements", "Acceptance"), CoverageTest.tables, strict=True):
        counts = Counter(row[1] for row in rows)
        totals = " ".join(f"{key}={counts[key]}" for key in ("MET", "PART", "GAP", "EXT"))
        print(f"{label} ({len(rows)}): {totals}")
