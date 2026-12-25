"""Record each evaluation in the existing isolated Python notification tests."""

import json
import sqlite3
import sys
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
from test_notifications import NotificationTests, nt, tasks, telegram

evaluate = nt.Engine.evaluate


def capture(engine, db, snap):
    # The test transaction may still be open. Copy only the three tables the
    # evaluator reads, preserving row order and the pre-evaluation queue.
    with closing(sqlite3.connect(":memory:")) as before:
        for table in ("config", "notification_state", "notification_jobs"):
            before.execute(db.execute("SELECT sql FROM sqlite_master WHERE name=?", (table,)).fetchone()[0])
            rows = db.execute("SELECT * FROM " + table)
            before.executemany(f"INSERT INTO {table} VALUES({','.join('?' * len(rows.description))})", rows)
        sql = "\n".join(before.iterdump())
    evaluate(engine, db, snap)
    print(json.dumps({
        "sql": sql, "settings": engine.settings.read(), "origin": engine.origin,
        "snap": snap, "fixed": tasks.fixed_ingresses(), "status": nt.status(db, engine.settings),
        "states": {key: json.loads(body) for key, body in db.execute("SELECT id,body FROM notification_state")},
        "messages": [list(row) for row in db.execute(
            "SELECT incident,episode,destination,body,due FROM notification_jobs ORDER BY id"
        )],
    }))


with patch.object(nt.Engine, "evaluate", capture), patch.object(
    telegram.http.client, "HTTPSConnection", side_effect=AssertionError("No network in replay")
):
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(NotificationTests)
    result = unittest.TextTestRunner().run(suite)
    sys.exit(not result.wasSuccessful())
