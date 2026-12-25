"""Compare the Rust HTTP service with the Python contracts, using disposable state only."""

import json
import os
import re
import select
import socket
import subprocess
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

import test_public as legacy
import server
import store
import tasks

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/debug/linkscope-server"
ENV = {k: v for k, v in os.environ.items() if not k.startswith("LINKSCOPE_")}


class Startup(unittest.TestCase):
    def test_state_must_be_outside_public_assets(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            assets = root / "static"
            assets.mkdir()
            (root / "alias").symlink_to(assets)
            run = subprocess.run([BINARY, "--dist", assets, "--state", root / "alias/private", "--port", "0"],
                                 env=ENV, capture_output=True, text=True, timeout=5)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn("Keep --state outside", run.stderr)
            self.assertFalse(any((assets / "private").glob("*")))


class ServerCase(unittest.TestCase):
    def start(self, *args, public=False, **flags):
        # The public origin is only a Host/Origin header on our loopback connection.
        port = 0
        if public:
            with closing(socket.socket()) as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
            args = (*args, "--public-origin", legacy.ORIGIN)
        p = subprocess.Popen(
            [BINARY, "--state", self.state, "--port", str(port), *args],
            env={**ENV, **flags}, stdout=subprocess.PIPE, text=True, cwd=ROOT,
        )
        self.addCleanup(p.stdout.close)
        self.addCleanup(p.wait, 5)
        self.addCleanup(p.terminate)
        self.assertTrue(select.select([p.stdout], [], [], 8)[0])
        line = p.stdout.readline().strip()
        if public:
            self.assertEqual(line, f"EPICYCLE {legacy.ORIGIN}/")
            self.host = "panel.example.test"
            self.origin = legacy.ORIGIN
        else:
            port = int(re.fullmatch(r"EPICYCLE http://localhost:(\d+)/", line)[1])
            self.host = f"127.0.0.1:{port}"
            self.origin = "http://" + self.host
        self.http = HTTPConnection("127.0.0.1", port, timeout=5)
        self.addCleanup(self.http.close)

    def request(self, path, method="GET", data=None, cookie="", identity=None, origin=None, **extra):
        headers = {"Host": self.host, "Origin": origin or self.origin, "X-Linkscope-Admin": "1",
                   "Cookie": cookie, "Content-Type": "application/json", **extra}
        if identity:
            headers["Authorization"] = "Bearer " + (self.state / "tokens" / identity).read_text()
        body = json.dumps(data).encode() if data is not None else None
        self.http.request(method, path, body, headers)
        response = self.http.getresponse()
        return response.status, response.headers, response.read()

    def api(self, path, *args, expected=200, **kwargs):
        code, _, raw = self.request("/api/v1/" + path, *args, **kwargs)
        self.assertEqual(code, expected, raw)
        return json.loads(raw)


class Public(ServerCase):
    # Run original assertions unmodified over real HTTP. No notification delivery
    # cases are selected here. Test messages are exercised with a mock in notify/.
    login = legacy.PublicPanel.login
    test_login = legacy.PublicPanel.test_login_roles_logout_reset_and_csrf
    test_expiry = legacy.PublicPanel.test_node_expiry_is_an_optional_calendar_date
    test_billing_months = legacy.PublicPanel.test_node_billing_months_are_independent_of_traffic_reset
    test_fixed_entries = legacy.PublicPanel.test_fixed_entries_exist_before_reports_and_ignore_dynamic_sources
    test_fixed_history = legacy.PublicPanel.test_fixed_reference_preserves_existing_history_and_keeps_carriers_separate
    test_collectors = legacy.PublicPanel.test_independent_collectors_redacted_history_and_retention
    test_credentials = legacy.PublicPanel.test_production_credential_boundaries
    test_dials = legacy.PublicPanel.test_dials_keep_host_hours_carrier_minutes_and_link_days_separate_from_bars
    test_fine_dial = legacy.PublicPanel.test_five_minute_dial_averages_successful_rounds_across_the_day
    test_trends = legacy.PublicPanel.test_scoped_and_paused_trends_keep_the_same_history

    def setUp(self):
        legacy.PublicPanel.setUp(self)
        self.start(public=True, LINKSCOPE_FIXED_INGRESS="zhejiang" if self._testMethodName.startswith("test_fixed") else "")

        # The original WSGI fixture has no rollup thread. Verify and remove
        # just the startup sample before replaying its single-round history case.
        if self._testMethodName == "test_fixed_history":
            for _ in range(100):
                row = self.db.execute("SELECT at,body FROM samples WHERE kind='summary' AND id='direct@1'").fetchone()
                if row:
                    break
                time.sleep(0.01)
            self.assertEqual(json.loads(row["body"])["estimates"], {"edge/zj-ct-icmp": None, "edge/zj-cu-icmp": None})
            with self.db:
                self.db.execute("DELETE FROM samples WHERE kind='summary' AND id='direct@1' AND at=?", (row["at"],))

    def test_admin_notifications_and_old_cookie(self):
        with self.db:
            token = legacy.accounts.login(self.db, {"role": "admin", "password": self.password})
        admin = f"__Host-linkscope={token}"
        self.api("notifications", expected=401)
        self.api("notifications", cookie=self.login("viewer"), expected=403)
        settings = self.api("notifications", cookie=admin)["settings"]
        changes = dict(settings, mutedLinks=["edge", "edge"])
        self.api("notifications", "PUT", changes, cookie=admin, expected=403, **{"X-Linkscope-Admin": "0"})
        saved = self.api("notifications", "PUT", changes, cookie=admin)
        self.assertEqual(saved["settings"]["mutedLinks"], ["edge"])
        self.assertNotIn("token", saved["settings"])
        self.api("notifications", "PUT", changes, cookie=admin, expected=409)
        self.assertEqual((self.state / "notifications.json").stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.request("/admin/notifications", cookie=admin)[2], (ROOT / "dist/notifications.html").read_bytes())
        self.api("state", expected=403, Host="wrong.test")
        self.api("state", Host="panel.example.test:443")
        cookie = self.login("admin")
        self.assertEqual(legacy.accounts.session(self.db, cookie)[0], "admin")


class Local(ServerCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name)
        self.at = store.now_ms() // 1000 * 1000 - 2000
        self.seed = ROOT / "examples/topology.json"
        flags = {"LINKSCOPE_ROUTE_TESTS": "1", "LINKSCOPE_FIXED_INGRESS": ""}
        self.enterContext(patch.dict(os.environ, flags))
        self.start("--initial-config", self.seed, **flags)
        self.db = store.connect(self.state)
        self.addCleanup(self.db.close)

    def report(self, identity, offset, expected=200, known="", **fields):
        packet = dict(reporter=identity, at=self.at + offset, **fields)
        return self.api(f"reports?tasks=1&known={known}", "POST", packet, identity=identity, expected=expected)

    def test_full_history_queue_keeps_probe_and_health_access(self):
        # Wait for each request to be admitted without timing a slow query.
        for _ in range(100):
            conn = self.enterContext(socket.create_connection(("127.0.0.1", self.http.port), timeout=3))
            conn.sendall((f"GET /api/v1/history HTTP/1.1\r\nHost: {self.host}\r\n"
                          "Content-Length: 1\r\nExpect: 100-continue\r\n\r\n").encode())
            self.assertIn(b"100 Continue", conn.recv(128))
        self.api("state", expected=503)
        self.assertIn("tasks", self.report("local", 0, host={"cpu": 5}))
        self.assertIn("planTag", self.api("tasks?reporter=local&source=system", identity="local"))
        self.assertEqual(self.api("health")["lastReport"], self.at)

    def test_concurrent_retries_and_config_writes(self):
        cfg = self.api("config")
        packet = dict(reporter="local", at=self.at, host=dict(boot=123, nic="eth0", txBytes=8000, rxBytes=6000))
        ready = Barrier(10, timeout=5)

        def send(i):
            client = ServerCase()
            client.host, client.origin, client.state = self.host, self.origin, self.state
            with closing(HTTPConnection("127.0.0.1", self.http.port, timeout=8)) as client.http:
                ready.wait()
                if i < 2:
                    return client.request("/api/v1/config", "PUT", cfg)[0]
                return client.api("reports?tasks=1", "POST", packet, identity="local")["tasks"]

        with ThreadPoolExecutor(max_workers=10) as pool:
            results = list(pool.map(send, range(10)))
        self.assertEqual(sorted(results[:2]), [200, 409])
        self.assertEqual(self.api("config")["revision"], cfg["revision"] + 1)
        self.assertTrue(all(plan["planTag"] for plan in results[2:]))
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='host'").fetchone()[0], 1)
        self.assertEqual(self.db.execute("SELECT sum(minutes) FROM presence").fetchone()[0], 1)

    def test_control_and_receipts(self):
        for who in ("hk-relay", "local", "client"):
            source = "system" if who == "local" else "simulated"
            task = self.api(f"tasks?reporter={who}&source={source}", identity=who)
            self.assertEqual(task, server.task_plan(self.db, who, source))
        # Exact multiples of a 4 KiB page can land halfway between two
        # shortest decimal representations. Python rounds these ties to even.
        host = dict(nic="eth0", boot=123, txBytes=1000, rxBytes=2000, processor="中文 🛰",
                    cpu=1e-6, up=1e-5, down=1.2345e-5, ramUsed=16385 * 4096 / store.GIB)
        packet = dict(reporter="local", at=self.at, host=host)
        with self.db:
            store.ingest(self.db, self.state, (self.state / "tokens/local").read_text(), packet)
        plan = self.report("local", 0, host=host)["tasks"]  # retry across implementations
        self.assertEqual(self.report("local", 0, host=host, known=plan["planTag"])["tasks"], {"unchanged": True})
        self.report("local", 0, host={}, expected=409)
        self.report("local", 1, host=host, links={"x": {}}, expected=409)
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='host'").fetchone()[0], 1)
        for invalid in (True, -1, 1.5, 2**63):
            self.report("local", 1, host={"tcp": invalid}, expected=400)
        self.report("local", 1, host=host)
        with self.db:
            store.ingest(self.db, self.state, (self.state / "tokens/local").read_text(), dict(packet, at=self.at+1))
        self.assertEqual(self.db.execute("SELECT sum(minutes) FROM presence").fetchone()[0], 1)
        self.api("health", expected=403, **{"X-Forwarded-For": "127.0.0.1"})
        self.assertEqual(self.request("/login")[0], 303)
        for uri, file in [("/", "index.html"), ("/admin", "admin.html"), ("/sw.js", "sw.js"),
                          ("/manifest.webmanifest", "manifest.webmanifest")]:
            status, headers, raw = self.request(uri)
            self.assertEqual(status, 200)
            self.assertEqual(raw, (ROOT / "dist" / file).read_bytes())
            self.assertEqual(headers["Content-Security-Policy"], server.CSP)

    def test_config_revisions_and_late_results(self):
        def plan():
            p = self.api("tasks?reporter=client&source=simulated", identity="client")
            self.assertEqual(p, server.task_plan(self.db, "client", "simulated"))
            return p["routes"]["us-main"]

        def send(t, task, latency, expected=200):
            item = {k: task[k] for k in ("observer", "target", "version")}
            item.update(status="ok", latency=latency)
            self.report("client", t, expected, source="simulated", routes={"us-main": item})

        first = plan()
        send(1, first, 182)
        cfg = self.api("config")
        tasks.mesh({k: cfg[k] for k in store.EMPTY})["routes"]["us-main"]["tail"] = ["sh-hk", "hk-jp"]
        saved = self.api("config", "PUT", cfg)
        self.api("config", "PUT", cfg, expected=409)
        second = plan()
        self.assertEqual(second["version"], first["version"] + 1)
        self.assertEqual(second["path"], ["sh", "hk-relay", "jp"])
        send(9, first, 900)
        send(4, second, 91)
        send(2, first, 812)
        send(2, first, 812)
        send(2, first, 812.0)  # A numeric representation change is the same archived result.
        send(2, first, 999, 409)
        current = store.config(self.db)[1]
        self.assertEqual({k: saved[k] for k in store.EMPTY}, current)
        for kind, key in (("route", "us-main"), ("link", "la-sjc")):
            self.assertEqual(self.api(f"versions?kind={kind}&id={key}"), tasks.versions(self.db, kind, key, current))
        for version, expected in ((1, [182, 812, 900]), (2, [91])):
            points = self.api(f"history?kind=route&id=us-main&minutes=5&resolution=samples&version={version}")
            self.assertEqual([p["v"]["latency"] for p in points if p["v"]], expected)

    def test_ipv4_mapped_v6_preserves_versions_and_peer_history_across_upgrade(self):
        ip = "::ffff:192.0.2.74"
        rev, cfg = store.config(self.db)
        tasks.mesh(cfg)["nodes"]["jp"]["address"] = ip
        with self.db:
            store.save_config(self.db, self.state, dict(cfg, revision=rev))
        original = self.api("config")
        saved = self.api("config", "PUT", original)
        for group in store.EMPTY:
            self.assertEqual(saved[group], original[group])
        versions = {r["id"]: r["version"] for r in saved["routes"]}
        session = dict(ip=ip, entry="sh", mode="TCP", latency=4, traffic={"jp-main": None})
        packet = dict(reporter="client", source="simulated", at=self.at, routeVersions=versions, sessions=[session])
        with self.db:
            store.ingest(self.db, self.state, (self.state / "tokens/client").read_text(), packet)
        self.report("client", 1, source="simulated", routeVersions=versions, sessions=[session])
        series = self.db.execute("SELECT DISTINCT id FROM samples WHERE kind='peer'").fetchall()
        self.assertEqual(len(series), 1)
        self.assertEqual(series[0][0], "peer-::ffff:c000:24a-sh")

    def test_legacy_proxy_and_collector_grants(self):
        def edit(**changes):
            cfg = self.api("config")
            route = next(r for r in cfg["routes"] if r["id"] == "us-main")
            route.update(changes)
            return self.api("config", "PUT", cfg)

        def manage(*args):
            subprocess.run([BINARY, "--state", self.state, *args], check=True, capture_output=True, env=ENV)

        def task():
            p = self.api("tasks?reporter=client", identity="client")
            self.assertEqual(p, server.task_plan(self.db, "client", "system"))
            return p["routes"]["us-main"]

        listener = "http://localhost:3210"
        for proxy in (listener + "/unused/..", "http://%6cocalhost:3210"):
            with self.assertRaises(store.Invalid):
                store.test_address(proxy, proxy=True)
            cfg = self.api("config")
            next(r for r in cfg["routes"] if r["id"] == "us-main")["testProxy"] = proxy
            self.api("config", "PUT", cfg, expected=400)
            self.assertEqual(self.api("config")["revision"], cfg["revision"])
        edit(testSource="system", testUrl="https://test.invalid/204", testProxy=listener)
        path = task()["links"]
        manage("allow-access", "home", "--route", "us-main")
        access = self.api("tasks?reporter=access.home", identity="access.home")
        self.assertEqual(list(access["profiles"]), ["us-main"])
        self.assertEqual(access["routes"], {})
        self.report("access.home", 1, host={}, expected=403)
        edit(entry="sjc", tail=[])
        self.assertIsNone(task()["proxy"])
        edit(entry="sh", tail=path)
        self.assertEqual(task()["proxy"], listener)
        edit(testSource="simulated")
        self.assertEqual(self.api("tasks?reporter=access.home", identity="access.home")["profiles"], {})
        manage("revoke-access", "home")
        self.assertFalse((self.state / "tokens/access.home").exists())
        token = self.state / "tokens/local"
        old = token.read_text()
        manage("rotate", "local")
        self.assertNotEqual(token.read_text(), old)
        self.assertEqual(token.stat().st_mode & 0o777, 0o600)
        self.api("tasks?reporter=local", Authorization=f"Bearer {old}", expected=403)

    def test_meter_source_and_calibration(self):
        def edit(**changes):
            cfg = self.api("config")
            next(n for n in cfg["nodes"] if n["id"] == "local").update(changes)
            self.api("config", "PUT", cfg)

        def sample(i, boot, nic, tx, rx, expected, source="system"):
            self.report("local", i, host=dict(boot=boot, nic=nic, txBytes=tx, rxBytes=rx), source=source)
            used = self.api("config")["usage"]["local"] * store.GIB
            self.assertEqual(used, expected)

        edit(direction="both", usedGiB=0)
        sample(1, 10, "eth0", 1000, 2000, 0)
        sample(2, 10, "eth0", 1020, 2100, 120)
        sample(2, 10, "eth0", 1020, 2100, 120)
        sample(3, 12, "eth0", 100, 5, 225)
        sample(4, 12, "eth1", 5000, 5000, 225)
        sample(5, 12, "eth1", 4000, 5100, 325)
        edit(usedGiB=1)
        sample(6, 12, "eth1", 4005, 5100, store.GIB + 5)
        edit(source="simulated")
        sample(7, 12, "eth1", 4100, 5200, store.GIB + 5, "simulated")
        edit(source="system")
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='host'").fetchone()[0], 6)
        self.assertIsNone(self.db.execute("SELECT id FROM latest WHERE kind='host'").fetchone())


if __name__ == "__main__":
    unittest.main()
