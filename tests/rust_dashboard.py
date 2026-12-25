"""Compare the Rust HTTP dashboard against Python on the same temporary SQLite data.

Run after cargo build --workspace, from the repository root.
"""

import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "backend"))
import dashboard
import rust_server
import server
import store


def populate(db, end):
    def sample(kind, key, at, **reading):
        store.write_sample(db, kind, key, at, reading)

    # Archive a route and link at an unaligned cutoff with an in-flight result.
    closed = end - 3_623_000
    old = dict(path=["sh", "hk-relay", "jp"], segments=[
        dict(id="sh-hk", version=0, mode="ICMP"), dict(id="hk-jp", version=0, mode="TCP")
    ])
    db.execute("INSERT INTO task_history VALUES('route','jp-main',0,?,?)", (closed, json.dumps(old)))
    sample("route", "jp-main@0", closed + 1000, status="ok", latency=100)
    sample("summary", "jp-main@0", closed, segmentSum=73)
    sample("link", "sh-hk@0", closed, latency=30, packetLoss=0)
    sample("link", "hk-jp@0", closed, latency=43, tcpTimeout=0)
    sample("link", "hk-jp@0", closed + 2000, latency=99, tcpTimeout=0)

    for i in range(1, 21):
        sample("link", "hk-jp@1", end // 300_000 * 300_000 - i * 300_000, latency=40, failureRate=0)
    # Closely spaced rounds, with gaps before, between and after the bursts.
    for ago in (240_500, 240_000, 110_001, 109_501):
        sample("link", "gz-hk@1", end - ago, latency=12, failureRate=0)
    for i in range(21):
        at = end - (20 - i) * 30_000
        sample("host", "hk-relay", at, cpu=i, up=None if i == 10 else i, down=i / 2)
        sample("reference", "sh/zj-ct-icmp", at, latency=10, packetLoss=0)
        sample("reference", "sh/zj-cu-icmp", at, latency=12, packetLoss=33.33 if 3 <= i < 14 else 0)
        sample("link", "sh-hk@1", at, latency=30, packetLoss=0)
        ms = None if i == 17 else 88 if i == 18 else 40
        sample("link", "hk-jp@1", at, latency=ms, failureRate=0 if ms else 100, tcpTimeout=0 if ms else 100)
        sample("peer", "peer-192.0.2.1-sh", at, latency=5, tcpTimeout=0)
        sample("summary", "jp-main@1", at, segmentSum=30 + ms if ms else None,
               estimates={f"sh/zj-{ref}-icmp": base + ms if ms else None for ref, base in (("ct", 40), ("cu", 42))})

    now = store.now_ms() - 1000
    sample("host", "hk-relay", now, cpu=10, up=2, down=5)
    sample("link", "sh-hk@1", now, latency=30, packetLoss=0)
    sample("link", "hk-jp@1", now, latency=41, failureRate=0)
    sample("reference", "sh/zj-ct-icmp", now, latency=9, packetLoss=0)
    sample("reference", "sh/zj-cu-icmp", now, latency=None, packetLoss=100)
    sample("route", "jp-main@1", now, status="ok", latency=129, source="simulated")
    sample("access", "client", now, source="simulated", routeVersions={"jp-main": 1, "us-direct": 1}, sessions=[
        dict(ip=ip, entry=entry, place="Test", provider="Example", mode="TCP", latency=5, tcpTimeout=0,
             traffic={route: dict(forward=3, reverse=2)})
        for ip, entry, route in (("192.0.2.1", "sh", "jp-main"), ("192.0.2.2", "sjc", "us-direct"))
    ])


class DashboardCompatibility(rust_server.ServerCase):
    def run_comparison(self, fixed):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name)
        store.init(self.state, ROOT / "examples/topology.json")
        db = store.connect(self.state)
        self.addCleanup(db.close)
        end = (store.now_ms() // 60_000 - 2) * 60_000
        with db:
            populate(db, end)

        self.start(LINKSCOPE_FIXED_INGRESS=os.environ["LINKSCOPE_FIXED_INGRESS"],
                   LINKSCOPE_ROUTE_TESTS=os.environ["LINKSCOPE_ROUTE_TESTS"])
        python = server.Application(self.state, {self.host})
        # The startup rollup already spent one frame's budget refreshing the
        # first three baselines. Give the Python reader the same first frame.
        deadline = time.monotonic() + 5
        while True:
            first = db.execute("SELECT min(at) FROM samples WHERE kind='summary' AND id='all'").fetchone()[0]
            if first is not None:
                break
            self.assertLess(time.monotonic(), deadline, "startup rollup timeout")
            time.sleep(0.02)
        dashboard.snapshot(db, first)

        def compare(endpoint, **params):
            path = "/api/v1/" + endpoint
            query = urlencode(params)
            actual = self.api(f"{endpoint}?{query}")
            env = dict(REQUEST_METHOD="GET", PATH_INFO=path, QUERY_STRING=query, HTTP_HOST=self.host)
            now = actual["now"] if endpoint == "state" else end
            with patch.object(dashboard, "now_ms", return_value=now):
                code, _, body = python.request(env)
            self.assertEqual(code, 200)
            self.assertEqual(actual, json.loads(body), query)
            return actual

        # Both readers see the same complete rollup even if the five-second timer fires.
        with db:
            db.execute("BEGIN IMMEDIATE")
            frame = compare("state", trend="jp-main")
            self.assertEqual(frame["summaries"]["jp-main"]["segmentSum"], 71)
            self.assertEqual(frame["summaries"]["jp-main"]["upload"], 3)
            if fixed:
                self.assertEqual(frame["summaries"]["jp-main"]["estimates"],
                                 {"sh/zj-ct-icmp": 80, "sh/zj-cu-icmp": None})
            else:
                self.assertEqual(frame["summaries"]["jp-main"]["status"], "ok")
                self.assertTrue(frame["links"][1]["via"])

            cases = [
                dict(kind="host", id="hk-relay", minutes=1440),
                dict(kind="host", id="hk-relay", minutes=1440, resolution="averages"),
                dict(kind="host", id="hk-relay", minutes=1440, resolution="dial", step=300),
                dict(kind="link", id="hk-jp", minutes=5, resolution="samples", metric="tcpLoss"),
                dict(kind="link", id="hk-jp", minutes=60, metric="tcpLoss"),
                dict(kind="reference", id="sh/zj-cu-icmp", minutes=1440, metric="loss"),
                dict(kind="link", id="gz-hk", minutes=5, resolution="bars"),
                dict(kind="link", id="hk-jp", minutes=10080, resolution="dial"),
                dict(kind="reference", id="sh/zj-cu-icmp", minutes=5, resolution="bars"),
                dict(kind="reference", id="sh/zj-ct-icmp", minutes=1440, resolution="dial", step=300),
                dict(kind="summary", id="jp-main", minutes=60, resolution="dial", peer="peer-192.0.2.1-sh"),
                dict(kind="summary", id="jp-main", minutes=60, resolution="trend"),
                dict(kind="summary", id="jp-main", minutes=60, resolution="bars", version=0, archive="route/jp-main/0"),
                dict(kind="link", id="hk-jp", minutes=60, resolution="bars", version=0, archive="route/jp-main/0"),
            ]
            for span in (5, 60, 1440):
                for carrier in ("sh/zj-ct-icmp", "sh/zj-cu-icmp"):
                    cases.append(dict(kind="summary", id="jp-main", minutes=span, resolution="bars", carrier=carrier))
            for case in cases:
                with self.subTest(**case):
                    compare("history", end=end, **case)

    @patch.dict(os.environ, LINKSCOPE_FIXED_INGRESS="zhejiang", LINKSCOPE_ROUTE_TESTS="")
    def test_fixed_ingress(self):
        self.run_comparison(True)

    @patch.dict(os.environ, LINKSCOPE_FIXED_INGRESS="", LINKSCOPE_ROUTE_TESTS="1")
    def test_dynamic_access(self):
        self.run_comparison(False)

    @patch.dict(os.environ, LINKSCOPE_FIXED_INGRESS="")
    def test_collectors_with_equal_timestamps_preserve_private_path_order(self):
        rust_server.legacy.PublicPanel.setUp(self)
        self.start(public=True, LINKSCOPE_FIXED_INGRESS="")
        stamp = store.now_ms() - 1000
        for i, name in enumerate(("mobile", "home")):
            with self.db:
                rust_server.legacy.manage(self.db, self.state, "allow-access", name, ["direct"])
            reporter = "access." + name
            reading = dict(ip="2001:db8::12", place=name, entry="edge", mode="TCP", latency=5+i,
                           traffic={"direct": None if i else {"forward": 3}})
            packet = dict(at=stamp, reporter=reporter, routeVersions={"direct": 1}, sessions=[reading])
            self.api("reports", "POST", packet, identity=reporter)
        frame = self.api("state")
        original = dashboard.snapshot(self.db, frame["now"], viewer_key=self.app.viewer_key)
        self.assertEqual(frame["links"], original["links"])
        self.assertEqual(frame["nodes"], original["nodes"])
        self.assertIsNone(frame["summaries"]["direct"]["upload"])
        self.assertNotIn("2001:db8", json.dumps(frame))


if __name__ == "__main__":
    unittest.main()
