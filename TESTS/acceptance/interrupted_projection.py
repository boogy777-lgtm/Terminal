"""Round 8, AT-50 / REC-02 / EVT-03. Requires the debug daemon and SQLite >=3.37.

Inject a write fault after input durability and before projection commit.
Compare restart with uninterrupted activation and multi-page CSV backfill.
"""
import csv
import json
import os
import sqlite3
import subprocess
import unittest
from contextlib import closing
from datetime import date, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
DAEMON = ROOT / "target/debug" / ("terminal-daemon.exe" if os.name == "nt" else "terminal-daemon")
BATCH = 128  # terminal_runtime::BATCH (also the daemon CSV import page size)
BARS = 300
FAULT = "injected projection fault"


def write_history(path):
    start = date(2024, 1, 1)
    unix_epoch = date(1970, 1, 1)
    with path.open("w", newline="", encoding="ascii") as output:
        writer = csv.writer(output)
        writer.writerow("date,open,high,low,close,volume,revision,available_at".split(","))
        for i in range(BARS):
            day = start + timedelta(days=i)
            close = 1_000_000 + i * 200 + (i * 17 % 19) * 100
            available_at = ((day - unix_epoch).days + 1) * 86_400
            writer.writerow((day, close - 50, close + 100, close - 100, close,
                             1_000 + i, 1, available_at))


def read_store(path):
    with closing(sqlite3.connect(path)) as db:
        inputs = db.execute("""
            SELECT seq, event_id, revision, available_at, payload
            FROM journal_input ORDER BY stream, seq
        """).fetchall()
        checkpoints = db.execute("""
            SELECT applied_seq, state FROM journal_checkpoint ORDER BY stream, applied_seq
        """).fetchall()
        outbox = db.execute("""
            SELECT namespace, id, payload, delivered FROM journal_outbox ORDER BY ordinal
        """).fetchall()
    return inputs, checkpoints, outbox


def cursors(rows):
    # SQLite flips the sign bit to keep u64 cursors ordered as signed integers.
    return [row[0] + (1 << 63) for row in rows]


class RecoveryTest(unittest.TestCase):
    def invoke(self, store, *args, error=None):
        run = subprocess.run([DAEMON, "--store", store, *args], cwd=ROOT, timeout=30,
                             encoding="utf-8", capture_output=True)
        if error is not None:
            self.assertNotEqual(run.returncode, 0, f"{run.args}: {run.stdout}")
            self.assertIn(error, run.stderr)
            self.assertEqual(run.stdout, "", "published a snapshot despite a failed commit")
            return None
        self.assertEqual(run.returncode, 0, f"{run.args}: {run.stderr}")
        return json.loads(run.stdout)

    def test_committed_input_uncommitted_projection_is_replayed_once(self):
        activate = ["--expected", "1", "--periods", "21,50,233"]
        with TemporaryDirectory() as folder:
            store = Path(folder) / "interrupted.db"
            original = self.invoke(store)
            expected = self.invoke(Path(folder) / "reference.db", *activate)
            with closing(sqlite3.connect(store)) as connection, connection:
                connection.execute("""
                    CREATE TRIGGER injected BEFORE INSERT ON journal_checkpoint
                    BEGIN SELECT RAISE(ABORT, 'injected projection fault'); END
                """)
            self.invoke(store, *activate, error=FAULT)
            with closing(sqlite3.connect(store)) as connection, connection:
                lag = connection.execute("""
                    SELECT (SELECT max(seq) FROM journal_input) -
                           (SELECT max(applied_seq) FROM journal_checkpoint)
                """).fetchone()[0]
                self.assertEqual(lag, 1)
                connection.execute("DROP TRIGGER injected")
            self.assertEqual(self.invoke(store), expected)
            self.assertEqual(self.invoke(store), expected)
            rolled_back = self.invoke(store, "--rollback", "--expected", "2")
            self.assertEqual(rolled_back["data"], original["data"])
            self.assertEqual(rolled_back["config_revision"], "3")

    def test_second_backfill_page_is_durable_before_projection_and_replayed_once(self):
        source = ("--series", "fixture.interrupted-projection.v1")
        with TemporaryDirectory() as folder:
            root = Path(folder)
            store, reference = root / "interrupted.db", root / "reference.db"
            history = root / "normalized.csv"
            write_history(history)
            args = (*source, "--import", history)

            expected = self.invoke(reference, *args)
            self.assertEqual(expected["quality"], "historical")
            self.assertEqual(expected["seq"], str(BARS))
            uninterrupted = read_store(reference)
            all_inputs, all_checkpoints, all_outbox = uninterrupted
            self.assertEqual(cursors(all_inputs), list(range(1, BARS + 1)))
            self.assertEqual(cursors(all_checkpoints), [BATCH, 2 * BATCH, BARS])
            self.assertEqual(all_outbox, [])

            # Open an empty historical store to create its schema, without seeding demo bars.
            self.invoke(store, *source, error="no history: provide --import")
            self.assertEqual(read_store(store), ([], [], []))
            with closing(sqlite3.connect(store)) as connection, connection:
                connection.execute("""
                    CREATE TRIGGER injected BEFORE INSERT ON journal_checkpoint
                    WHEN EXISTS (SELECT 1 FROM journal_checkpoint)
                    BEGIN SELECT RAISE(ABORT, 'injected projection fault'); END
                """)
            self.invoke(store, *args, error=FAULT)
            inputs, checkpoints, outbox = read_store(store)
            self.assertEqual(inputs, all_inputs[:2 * BATCH], "only pages 1 and 2 are durable")
            self.assertEqual(checkpoints, all_checkpoints[:1], "only page 1 is applied")
            self.assertEqual(cursors(inputs)[-1] - cursors(checkpoints)[-1], BATCH)
            self.assertEqual(outbox, [])
            with closing(sqlite3.connect(store)) as connection, connection:
                connection.execute("DROP TRIGGER injected")

            self.assertEqual(self.invoke(store, *args), expected)
            self.assertEqual(read_store(store), uninterrupted)
            self.assertEqual(self.invoke(store, *args), expected)
            self.assertEqual(read_store(store), uninterrupted)


if __name__ == "__main__":
    unittest.main()
