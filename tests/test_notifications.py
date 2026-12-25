import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "backend"))
import notifications as nt
import telegram
import tasks
import watchdog
from dashboard import record_summaries, snapshot
from store import Invalid, config, connect, ingest, init, now_ms

TOKEN = "123456:" + "t" * 35


class NotificationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name)
        seed = self.path / "seed.json"
        seed.write_text(json.dumps({
            "nodes": [{"id": "edge", "name": "Entry", "kind": "agent", "quotaGiB": 100, "usedGiB": 0, "resetDay": 1},
                      {"id": "shared", "name": "Shared", "kind": "shared", "address": "192.0.2.9", "port": 443, "quotaGiB": 200}],
            "links": [{"id": "segment", "name": "Entry to exit", "from": "edge", "to": "shared", "mode": "TCP", "observer": "edge"}],
            "routes": [{"id": "main", "name": "Main", "entry": "edge", "tail": ["segment"]},
                       {"id": "other", "name": "Shared route", "entry": "edge", "tail": ["segment"]}],
        }))
        init(self.path, seed)
        self.db = connect(self.path)
        self.addCleanup(self.db.close)
        self.settings = nt.Settings(self.path)
        self.settings.save({"revision": 0, "token": TOKEN, "chatId": "12345678", "enabled": True})
        self.engine = nt.Engine(self.settings, "https://monitor.example.test")
        self.base = now_ms()
        self.send = Mock(return_value=1)
        self.sender = nt.Dispatcher(self.path, self.settings, self.send)
        self.token = (self.path / "tokens/edge").read_text()
        self.version = config(self.db)[1]["links"][0]["version"]

    def report(self, seconds, latency=10, *, host=True, link=True, references=None):
        at = self.base + seconds * 1000
        report = {"reporter": "edge", "at": at}
        if host:
            report["host"] = {}
        if link:
            report["links"] = {"segment": {"version": self.version, "observer": "edge", "target": "shared",
                                           "latency": latency, "failureRate": 100 if latency is None else 0,
                                           "tcpTimeout": 100 if latency is None else 0}}
        if references is not None:
            report["references"] = {key: {**value, "mode": "ICMP", "region": "Zhejiang", "provider": "Telecom" if key == "zj-ct" else "Unicom"}
                                    for key, value in references.items()}
        with patch("store.now_ms", return_value=at), self.db:
            ingest(self.db, self.path, self.token, report)
        return at

    def evaluate(self, seconds, **override):
        at = self.base + seconds * 1000
        with self.db:
            frame = snapshot(self.db, at)
            for link in frame["links"]:
                link.update(override)
            self.engine.evaluate(self.db, frame)

    def jobs(self, status=None):
        rows = [dict(row) for row in self.db.execute("SELECT * FROM notification_jobs ORDER BY id")]
        return [r for r in rows if r["status"] == status] if status else rows

    def deliver(self, seconds):
        return self.sender.deliver_one(self.db, self.base + seconds * 1000)

    @patch.dict(os.environ, {"LINKSCOPE_FIXED_INGRESS": ""})
    def test_dynamic_peers_do_not_interrupt_the_summary_and_notification_loop(self):
        versions = {r["id"]: r["version"] for r in config(self.db)[1]["routes"]}
        report = {
            "reporter": "client", "at": self.base, "routeVersions": versions,
            "sessions": [{"ip": "192.0.2.10", "entry": "edge", "mode": "TCP", "latency": 8,
                          "traffic": {"main": {"forward": 3}}}],
        }
        with self.db:
            ingest(self.db, self.path, (self.path / "tokens/client").read_text(), report)
        with self.db, patch("dashboard.now_ms", return_value=self.base):
            snap = record_summaries(self.db, {})
            self.engine.evaluate(self.db, snap)
        self.assertEqual([n["kind"] for n in snap["nodes"] if n.get("sourceIp")], ["peer"])
        self.assertFalse(self.jobs())
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='summary'").fetchone()[0], 3)

    def test_unique_rounds_restart_recovery_and_shared_route_deduplication(self):
        for seconds in (0, 30, 60):
            self.report(seconds, None)
            self.evaluate(seconds)
            self.evaluate(seconds + 5)
            if seconds < 60:
                self.assertEqual(self.jobs(), [])
        self.assertEqual(len(self.jobs()), 1)
        self.assertIn("EPICYCLE · Alert", self.jobs()[0]["body"])
        self.assertIn("Main, Shared route", self.jobs()[0]["body"])
        self.deliver(65)
        self.engine = nt.Engine(nt.Settings(self.path))
        self.evaluate(70)
        self.assertEqual(len(self.jobs()), 1)
        for seconds in (90, 120, 150):
            self.report(seconds)
            self.evaluate(seconds)
        self.assertEqual([j["phase"] for j in self.jobs()], ["alarm", "recovery"])
        self.assertIn("Duration", self.jobs()[-1]["body"])
        self.deliver(155)
        self.assertEqual(self.send.call_count, 2)

    def test_missing_data_is_not_recovery_and_offline_observer_is_grouped(self):
        for seconds in (0, 30, 60):
            self.report(seconds, None)
            self.evaluate(seconds)
        self.deliver(60)
        self.evaluate(125)
        self.evaluate(160)
        pending = self.jobs("pending")
        self.assertEqual([j["incident"] for j in pending], ["host:edge"])
        self.assertFalse(any(j["phase"] == "recovery" for j in self.jobs()))
        self.deliver(160)
        self.report(165, None)
        self.evaluate(165)
        for seconds in (170, 175, 180, 185, 190, 195):
            self.report(seconds, host=True, link=False)
            self.evaluate(seconds)
        self.assertTrue(any(j["incident"] == "host:edge" and j["phase"] == "recovery" for j in self.jobs()))

    def test_missing_task_with_live_observer_and_recovery(self):
        self.report(0)
        self.evaluate(0)
        for seconds in (30, 60, 90):
            self.report(seconds, link=False)
            self.evaluate(seconds)
        self.assertEqual([j["incident"] for j in self.jobs()], ["missing:segment"])
        self.deliver(90)
        self.report(120)
        self.evaluate(120)
        self.assertEqual(self.jobs()[-1]["phase"], "recovery")

    def test_latency_requires_sustained_evidence_and_clears_stably(self):
        for seconds in range(0, 181, 30):
            self.report(seconds, 50)
            self.evaluate(seconds, baseline=10, elevated=True)
        self.assertEqual([j["incident"] for j in self.jobs()], ["latency:segment"])
        self.deliver(180)
        for seconds in (210, 240, 270):
            self.report(seconds)
            self.evaluate(seconds, baseline=10, elevated=False)
        self.assertEqual(self.jobs()[-1]["phase"], "recovery")

    @patch.dict(os.environ, {"LINKSCOPE_FIXED_INGRESS": "zhejiang"})
    def test_icmp_hysteresis_escalation_and_clean_rounds(self):
        for seconds, loss in ((0, 33.3), (30, 0), (60, 33.3), (90, 0), (120, 33.3), (150, 100), (180, 100)):
            refs = {"zj-ct": {"latency": 10 if loss != 100 else None, "packetLoss": loss},
                    "zj-cu": {"latency": 10, "packetLoss": 0}}
            self.report(seconds, references=refs)
            self.evaluate(seconds)
            if seconds < 120:
                self.assertEqual(self.jobs(), [])
            self.deliver(seconds)
        self.assertEqual([j["phase"] for j in self.jobs()], ["alarm", "escalation"])
        for seconds in (210, 240, 270):
            refs = {key: {"latency": 10, "packetLoss": 0} for key in ("zj-ct", "zj-cu")}
            self.report(seconds, references=refs)
            self.evaluate(seconds)
        self.assertEqual(self.jobs()[-1]["phase"], "recovery")

    def test_mute_retains_current_fault_and_drops_recovered_backlog(self):
        cfg = self.settings.public()
        self.settings.save({**cfg, "muteUntil": self.base + 200_000})
        for seconds in (0, 30, 60):
            self.report(seconds, None)
            self.evaluate(seconds)
        self.assertEqual(self.jobs(), [])
        self.settings.save({**self.settings.public(), "muteUntil": 0})
        self.evaluate(65)
        self.assertEqual(len(self.jobs("pending")), 1)
        # If a queued fault resolves before it can be sent, don't emit a phantom recovery.
        for seconds in (90, 120, 150):
            self.report(seconds)
            self.evaluate(seconds)
        self.assertEqual(len(self.jobs()), 1)
        self.assertEqual(self.jobs()[0]["status"], "cancelled")
        self.assertFalse(self.deliver(150))

    @patch.dict(os.environ, {"LINKSCOPE_FIXED_INGRESS": "zhejiang"})
    def test_link_mute_preserves_measurements_and_only_silences_selected_segment(self):
        key = "peer-fixed-zj-ct-edge"
        before = tasks.assignments(config(self.db)[1], "edge", "system")
        self.settings.save({**self.settings.public(), "mutedLinks": [key]})
        self.assertEqual(tasks.assignments(config(self.db)[1], "edge", "system"), before)
        self.assertEqual(set(before["references"]), {"zj-ct", "zj-cu"})
        for seconds in (0, 30, 60):
            refs = {carrier: {"latency": None, "packetLoss": 100} for carrier in ("zj-ct", "zj-cu")}
            self.report(seconds, None, references=refs)
            self.evaluate(seconds)
        frame = snapshot(self.db, self.base + 60_000)
        ct = next(link for link in frame["links"] if link["id"] == key)
        self.assertEqual(ct["reading"]["packetLoss"], 100)
        self.assertEqual(ct["reading"]["lossAlert"], "critical")
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='reference' AND id='edge/zj-ct-icmp'").fetchone()[0], 3)
        self.assertEqual({j["incident"] for j in self.jobs()}, {"link:segment", "link:peer-fixed-zj-cu-edge"})
        active = nt.status(self.db, self.settings)["active"]
        self.assertTrue(any(item["muted"] and "Zhejiang Telecom" in item["title"] for item in active))
        # Muting also covers sustained latency and missing measurements on this segment.
        for seconds in range(90, 271, 30):
            refs = {carrier: {"latency": 50 if carrier == "zj-ct" else 10, "packetLoss": 0} for carrier in ("zj-ct", "zj-cu")}
            self.report(seconds, references=refs)
            with self.db:
                frame = snapshot(self.db, self.base + seconds * 1000)
                next(link for link in frame["links"] if link["id"] == key).update(baseline=10, elevated=True)
                self.engine.evaluate(self.db, frame)
        state = json.loads(self.db.execute("SELECT body FROM notification_state WHERE id=?", ("latency:" + key,)).fetchone()[0])
        self.assertEqual(state["level"], 1)
        self.assertTrue(state["muted"])
        for seconds in (300, 330, 360):
            self.report(seconds, references={"zj-cu": {"latency": 10, "packetLoss": 0}})
            self.evaluate(seconds)
        state = json.loads(self.db.execute("SELECT body FROM notification_state WHERE id=?", ("missing:" + key,)).fetchone()[0])
        self.assertEqual(state["level"], 1)
        self.assertTrue(state["muted"])
        self.assertFalse(any(j["incident"].endswith(":" + key) for j in self.jobs()))
        self.evaluate(425)
        self.assertIn("host:edge", {j["incident"] for j in self.jobs()})

    def test_link_mute_cancels_queued_messages_before_next_evaluation_and_resumes(self):
        for seconds in (0, 30, 60):
            self.report(seconds, None)
            self.evaluate(seconds)
        self.assertEqual(len(self.jobs("pending")), 1)
        with self.db:
            for kind, phase in (("latency", "alarm"), ("missing", "recovery")):
                nt.enqueue(self.db, self.settings.read(), kind + ":segment", self.base, phase, "test", "test", self.base)
        self.settings.save({**self.settings.public(), "mutedLinks": ["segment"]})
        self.settings = nt.Settings(self.path)
        self.sender = nt.Dispatcher(self.path, self.settings, self.send)
        self.engine = nt.Engine(self.settings)
        self.assertFalse(self.deliver(65))
        self.assertEqual(len(self.jobs("cancelled")), 3)
        self.send.assert_not_called()
        self.evaluate(65)
        # An unresolved fault can notify again after unmuting.
        self.settings.save({**self.settings.public(), "mutedLinks": []})
        self.evaluate(70)
        self.assertEqual(len(self.jobs("pending")), 1)
        self.deliver(70)
        self.settings.save({**self.settings.public(), "mutedLinks": ["segment"]})
        for seconds in (90, 120, 150):
            self.report(seconds)
            self.evaluate(seconds)
        self.settings.save({**self.settings.public(), "mutedLinks": []})
        self.evaluate(155)
        self.assertEqual(len(self.jobs()), 4)
        self.assertEqual(self.send.call_count, 1)

    def test_quota_unknown_unlimited_and_thresholds_once_per_period(self):
        self.report(0)
        for seconds, used in enumerate((81, 85, 91, 96, 50, 96)):
            with self.db:
                self.db.execute("UPDATE meter SET used=? WHERE id='edge'", (used * 1024**3,))
            self.evaluate(seconds)
            self.deliver(seconds)
        self.assertEqual(len(self.jobs()), 3)
        self.assertTrue(all(j["incident"] == "quota:edge" for j in self.jobs()))

    def test_settings_secret_redaction_conflict_permissions_and_restart(self):
        self.assertNotIn(TOKEN, json.dumps(nt.status(self.db, self.settings)))
        self.assertEqual((self.path / "notifications.json").stat().st_mode & 0o777, 0o600)
        self.assertEqual(nt.Settings(self.path).read(), self.settings.read())
        with self.assertRaises(Invalid) as caught:
            self.settings.save({"revision": 0})
        self.assertEqual(caught.exception.status, 409)
        for change in ({"token": "bad-token"}, {"chatId": "https://bad.test"}, {"offlineSeconds": 1}, {"enabled": "yes"}, {"topicId": -1}):
            with self.assertRaises(Invalid):
                self.settings.save({**self.settings.public(), **change})
        for muted in (None, "segment", [None], ["host:edge"], ["segment"] * 65):
            with self.assertRaises(Invalid):
                self.settings.save({**self.settings.public(), "mutedLinks": muted})
        self.settings.save({**self.settings.public(), "mutedLinks": ["segment", "segment"]})
        self.assertEqual(self.settings.public()["mutedLinks"], ["segment"])
        self.settings.read()["mutedLinks"].clear()
        self.assertEqual(self.settings.public()["mutedLinks"], ["segment"])

    def test_delivery_retry_rate_limit_persistent_jobs_and_changed_destination(self):
        nt.test_message(self.db, self.settings, None)
        self.db.commit()
        self.send.side_effect = telegram.DeliveryError("Telegram rate limit reached. Try again later.", 60)
        self.deliver(1)
        self.assertEqual(self.jobs()[0]["attempts"], 1)
        self.assertFalse(self.deliver(30))
        self.send.side_effect = None
        self.deliver(62)
        self.assertEqual(self.jobs()[0]["status"], "sent")
        # The network callback can write to SQLite: there is no transaction held across I/O.
        def callback(*args):
            with connect(self.path) as other:
                other.execute("INSERT INTO events VALUES(1,'host','edge','test','mint')")
            return 2
        self.sender.send = callback
        with self.db:
            nt.enqueue(self.db, self.settings.read(), "test2", 0, "test", "test", "test", self.base)
        self.deliver(62)
        with self.db:
            nt.enqueue(self.db, self.settings.read(), "test3", 0, "test", "test", "test", self.base)
        self.settings.save({**self.settings.public(), "chatId": "87654321"})
        self.assertFalse(self.deliver(65))
        self.assertEqual(self.jobs()[-1]["status"], "cancelled")


class TransportTests(unittest.TestCase):
    def test_tls_api_and_errors_do_not_include_credentials(self):
        with patch("telegram.http.client.HTTPSConnection") as factory:
            connection = factory.return_value
            response = connection.getresponse.return_value
            response.status = 200
            response.read.return_value = b'{"ok":true,"result":{"message_id":42}}'
            self.assertEqual(telegram.send(TOKEN, "12345678", "hello", 5), 42)
            payload = json.loads(connection.request.call_args.args[2])
            self.assertEqual(payload["message_thread_id"], 5)
            for code, retry in ((401, None), (403, None), (429, 120), (500, 30), (302, 30)):
                response.status = code
                response.read.return_value = json.dumps({"ok": False, "error_code": code, "description": TOKEN, "parameters": {"retry_after": 120}}).encode()
                with self.assertRaises(telegram.DeliveryError) as caught:
                    telegram.send(TOKEN, "12345678", "hello")
                self.assertEqual(caught.exception.retry_after, retry)
                self.assertNotIn(TOKEN, str(caught.exception))

    def test_watchdog_confirmed_failure_restart_recovery_and_stale_response(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "state.json"
            sender = Mock(return_value=10)
            cfg = {"token": TOKEN, "chatId": "12345678", "origin": "https://monitor.example.test"}
            monitor = watchdog.Monitor(cfg, path, sender)
            for now in (100, 115, 130, 145, 160):
                monitor.tick("Dashboard unreachable", now)
            self.assertEqual(sender.call_count, 1)
            monitor = watchdog.Monitor(cfg, path, sender)
            monitor.tick("Dashboard unreachable", 175)
            self.assertEqual(sender.call_count, 1)
            for now in (190, 205, 220):
                monitor.tick(None, now)
            self.assertEqual(sender.call_count, 2)
            self.assertIn("Dashboard recovered", sender.call_args.args[2])
        with patch("watchdog.urllib.request.urlopen") as request, patch("watchdog.time.time_ns", return_value=1_000_000_000_000):
            response = request.return_value.__enter__.return_value
            for data in ([], {"agents": 0, "now": 0}, {"agents": 1, "now": 1000000, "lastReport": 800000}):
                response.read.return_value = json.dumps(data).encode()
                self.assertIsNotNone(watchdog.inspect_panel(cfg["origin"]))
            response.read.return_value = b'{"agents":1,"now":1000000,"lastReport":999000}'
            self.assertIsNone(watchdog.inspect_panel(cfg["origin"]))


if __name__ == "__main__":
    unittest.main()
