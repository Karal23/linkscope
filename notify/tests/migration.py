"""Create and then reopen the same isolated Python notification DB around a Rust run."""

import sys
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "backend"))
import notifications as nt
import store
import telegram

state = Path(sys.argv[1])
start = 1_700_000_000_000
store.init(state, None)
settings = nt.Settings(state)
engine = nt.Engine(settings)
with closing(store.connect(state)) as db, patch.object(
    telegram.http.client, "HTTPSConnection", side_effect=AssertionError("No network in migration test")
):
    def observe(at, last):
        with db:
            engine.evaluate(db, {"now": at, "routes": [], "links": [],
                                 "nodes": [{"id": "edge", "name": "Entry", "kind": "agent", "last": last}]})

    if sys.argv[2] == "prepare":
        settings.save({"revision": 0, "enabled": True, "chatId": "-123456", "topicId": 17,
                       "token": "123456:" + "x" * 35})
        observe(start, start - 70_000)
        fail = Mock(side_effect=telegram.DeliveryError("rate limited", 60))
        assert nt.Dispatcher(state, settings, fail).deliver_one(db, start)
        fail.assert_called_once()
    else:
        assert settings.read()["revision"] == 2
        assert settings.read()["topicId"] == 17
        sender = Mock(return_value=99)
        queue = nt.Dispatcher(state, settings, sender)
        assert not queue.deliver_one(db, start + 59_999)
        assert queue.deliver_one(db, start + 60_000)
        observe(start + 95_000, start + 95_000)
        assert queue.deliver_one(db, start + 95_000)
        assert sender.call_count == 2
        assert [tuple(row) for row in db.execute(
            "SELECT phase,status,attempts FROM notification_jobs ORDER BY id"
        )] == [("alarm", "sent", 2), ("recovery", "sent", 1)]
