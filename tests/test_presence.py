import sys
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "backend"))
from dashboard import record_summaries, snapshot
from store import DAY, config, connect, ingest, init, save_config

MIDNIGHT = int(datetime(2026, 5, 31, 16, tzinfo=timezone.utc).timestamp() * 1000)
MINUTE = 60_000


class PresenceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name)
        init(self.state, None)
        self.db = connect(self.state)
        self.addCleanup(self.db.close)
        self.change(MIDNIGHT - DAY, "system")

    def change(self, at, source):
        nodes = [dict(id="edge", name="Edge", kind="agent", source=source)] if source else []
        with self.db, patch("store.now_ms", return_value=at):
            rev, _ = config(self.db)
            save_config(self.db, self.state, dict(revision=rev, nodes=nodes, links=[], routes=[]))

    def report(self, at, source="system", *, ahead=0):
        token = (self.state / "tokens" / "edge").read_text()
        with self.db, patch("store.now_ms", return_value=at - ahead):
            ingest(self.db, self.state, token, dict(reporter="edge", at=at, source=source, host={"cpu": 5}))

    def days(self, at):
        return next(n["availability"] for n in snapshot(self.db, at)["nodes"] if n["id"] == "edge")

    def test_first_report_minute_deduplication_and_utc8_midnight(self):
        self.assertEqual(self.days(MIDNIGHT), [None] * 30)
        self.report(MIDNIGHT - 3 * MINUTE)
        self.report(MIDNIGHT - 3 * MINUTE + 5000)
        self.report(MIDNIGHT - MINUTE)
        self.assertEqual(self.days(MIDNIGHT), [None] * 28 + [2 / 3, None])
        self.report(MIDNIGHT + 5000)
        self.assertEqual(self.days(MIDNIGHT + MINUTE + 1000)[-1], 1)
        self.assertEqual(self.days(MIDNIGHT + 2 * MINUTE)[-1], 1 / 2)
        self.report(MIDNIGHT + 2 * MINUTE)
        self.assertEqual(self.days(MIDNIGHT + 2 * MINUTE)[-1], 2 / 3)
        self.assertEqual(self.days(MIDNIGHT + DAY * 2 + MINUTE)[-3:], [2 / 1440, 0, 0])

    def test_accepted_clock_skew_at_minute_boundary(self):
        self.report(MIDNIGHT)
        self.report(MIDNIGHT + MINUTE)
        self.report(MIDNIGHT + 2 * MINUTE, ahead=1000)
        self.assertEqual(self.days(MIDNIGHT + 2 * MINUTE - 1000)[-1], 1)

    def test_migration_backfills_known_minutes_only_once(self):
        self.report(MIDNIGHT - MINUTE)
        self.report(MIDNIGHT - 5000)
        self.report(MIDNIGHT + MINUTE)
        with self.db:
            self.db.executescript("DROP TABLE presence; DROP TABLE monitoring; PRAGMA user_version=1;")
        init(self.state, None)
        self.assertEqual(self.days(MIDNIGHT + 2 * MINUTE), [None] * 28 + [1, 1 / 2])
        with self.db:
            self.db.execute("DELETE FROM samples")
        init(self.state, None)
        self.assertEqual(self.days(MIDNIGHT + 2 * MINUTE), [None] * 28 + [1, 1 / 2])

    def test_source_switch_preserves_each_history_and_excludes_unmonitored_time(self):
        self.report(MIDNIGHT)
        self.change(MIDNIGHT + 2 * MINUTE, "simulated")
        self.assertEqual(self.days(MIDNIGHT + DAY), [None] * 30)
        self.report(MIDNIGHT + DAY, "simulated")
        self.change(MIDNIGHT + DAY + MINUTE, "system")
        self.report(MIDNIGHT + 2 * DAY + MINUTE)
        self.assertEqual(self.days(MIDNIGHT + 2 * DAY + MINUTE)[-3:], [1 / 2, None, 1])
        self.change(MIDNIGHT + 2 * DAY + MINUTE, "simulated")
        self.assertEqual(self.days(MIDNIGHT + 2 * DAY + MINUTE)[-3:], [None, 1, None])
        self.change(MIDNIGHT + 3 * DAY, None)
        self.change(MIDNIGHT + 3 * DAY, "system")
        self.assertEqual(self.days(MIDNIGHT + 3 * DAY), [None] * 30)

    def test_expiry_keeps_long_outages_known_after_samples_are_gone(self):
        self.report(MIDNIGHT)
        later = MIDNIGHT + 30 * DAY + MINUTE
        with self.db, patch("dashboard.now_ms", return_value=later):
            record_summaries(self.db, {})
        self.assertFalse(self.db.execute("SELECT 1 FROM presence").fetchone())
        self.assertEqual(self.days(later), [0] * 30)
