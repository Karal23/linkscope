"""Exercise the Rust agent against the original backend on loopback only.

Run after cargo build -p linkscope-agent with python3 agent/tests/test_interop.py.
The two Zhejiang targets are replaced in the panel before the first assignment.
"""

import io
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from https_fixture import certificates

sys.path.insert(0, str(ROOT / "backend"))
import server
import store
import tasks


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        # Stand in for the tunnel target and verify TLS mode sends no HTTP request.
        self.send_response_only(200)
        self.end_headers()
        self.close_connection = True
        with self.server.context.wrap_socket(self.connection, server_side=True) as sock:
            self.server.tunnels.append((self.path, sock.recv(1)))

    def do_GET(self):
        if self.path.startswith("http://"):
            self.server.gets.append(self.path)
            self.send_response(204)
            self.end_headers()
            return

        parsed = urlsplit(self.path)
        raw = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        request = json.loads(raw) if raw else {}
        self.server.requests.append((self.client_address, self.path, raw))
        extra = []
        if self.server.redirect:
            status, body = 302, b"{}"
            extra = [("Location", "/redirected")]
        elif "reject" in request.get("links", {}):
            status, body = 409, b"{}"
        else:
            env = dict(
                HTTP_HOST=self.headers["Host"], REQUEST_METHOD=self.command, PATH_INFO=parsed.path,
                QUERY_STRING=parsed.query, CONTENT_TYPE=self.headers.get("Content-Type", ""),
                CONTENT_LENGTH=str(len(raw)), HTTP_AUTHORIZATION=self.headers.get("Authorization", ""),
            )
            env["wsgi.input"] = io.BytesIO(raw)
            statuses = []
            body = b"".join(self.server.app(env, lambda s, _: statuses.append(s)))
            status = int(statuses[0].split()[0])

        self.server.replies.append(json.loads(body))
        if self.server.drop_ack and request.get(self.server.drop_ack):
            self.server.drop_ack = None
            self.close_connection = True
            return
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        for key, value in extra:
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_GET


class AgentInterop(unittest.TestCase):
    def setUp(self):
        clean = {key: value for key, value in os.environ.items()
                 if not key.lower().endswith("_proxy") and key not in ("SSL_CERT_DIR", "SSL_CERT_FILE")}
        clean.update(LINKSCOPE_FIXED_INGRESS="zhejiang", LINKSCOPE_ROUTE_TESTS="1")
        self.patch(patch.dict(os.environ, clean, clear=True))
        points = {key: dict(value, host="127.0.0.1") for key, value in tasks.fixed_ingresses().items()}
        self.patch(patch.object(tasks, "fixed_ingresses", return_value=points))
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.state = Path(tmp.name)
        http = self.http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        http.drop_ack = None
        http.redirect = False
        http.requests, http.replies, http.gets, http.tunnels = [], [], [], []
        self.url = f"http://127.0.0.1:{http.server_port}"
        self.seed = {
            "nodes": [
                {"id": "edge", "name": "Entry", "kind": "agent"},
                {"id": "end", "name": "Target", "kind": "shared", "address": "127.0.0.1", "port": http.server_port},
            ],
            "links": [{"id": "fast", "name": "TCP", "from": "edge", "to": "end", "mode": "TCP", "observer": "edge"}],
            "routes": [
                {"id": "proxy", "name": "A", "entry": "edge", "tail": ["fast"], "test": True,
                 "testProxy": self.url, "testUrl": "http://127.0.0.1:1/example?x=y"},
                {"id": "tunnel", "name": "B", "entry": "edge", "tail": ["fast"], "test": True,
                 "testProxy": self.url, "testUrl": "https://127.0.0.1:1", "testMode": "tls"},
            ],
        }
        seed = self.state / "seed.json"
        seed.write_text(json.dumps(self.seed))
        store.init(self.state, seed)
        self.db = store.connect(self.state)
        self.addCleanup(self.db.close)
        http.app = server.Application(self.state, {self.url[7:]})
        self.addCleanup(http.server_close)
        self.addCleanup(http.shutdown)
        threading.Thread(target=http.serve_forever, args=(0.05,), daemon=True).start()

    def patch(self, mock):
        mock.start()
        self.addCleanup(mock.stop)

    def command(self, reporter="edge", python=False):
        binary = [sys.executable, ROOT / "probes/agent.py"] if python else [ROOT / "target/debug/linkscope-agent"]
        return [*binary, "--id", reporter, "--url", self.url, "--nic", "lo",
                "--token-file", self.state / "tokens" / reporter]

    def once(self, reporter="edge", python=False, failed=False, **env):
        result = subprocess.run([*self.command(reporter, python), "--once"], capture_output=True,
                                timeout=12, env={**os.environ, **env})
        self.assertEqual(bool(result.returncode), failed, result.stderr)
        return [json.loads(body) for _, _, body in self.http.requests if body]

    def test_python_parity_and_replay_after_commit(self):
        legacy = self.once(python=True)
        self.http.requests.clear()
        self.http.drop_ack = "links"
        reports = self.once()
        self.assertEqual(len(reports), 4)
        first, link, replay, regional = reports
        self.assertEqual(set(first["host"]), set(legacy[0]["host"]))
        for key in ("version", "nic", "boot", "kernel", "os", "processor", "cores", "arch", "virt"):
            self.assertEqual(first["host"][key], legacy[0]["host"][key])
        self.assertEqual(first["host"]["nic"], "lo")
        self.assertEqual(first["source"], "system")
        self.assertIn("?tasks=1", self.http.requests[0][1])
        self.assertEqual(self.http.requests[0][0], self.http.requests[1][0])
        self.assertNotEqual(self.http.requests[1][0], self.http.requests[2][0])
        self.assertEqual(self.http.requests[1][2], self.http.requests[2][2])
        self.assertEqual(link, replay)
        self.assertLess(first["at"], link["at"])
        self.assertLess(link["at"], regional["at"])
        self.assertEqual(link["links"]["fast"]["tcpTimeout"], 0)
        self.assertEqual(set(regional["references"]), {"zj-cu", "zj-ct"})
        for sample in regional["references"].values():
            self.assertEqual(sample["packetLoss"], 0)
            self.assertIsNotNone(sample["latency"])
            self.assertNotIn("host", sample)
        counts = dict(self.db.execute("SELECT kind,count(*) FROM samples GROUP BY kind"))
        self.assertEqual(counts, {"host": 2, "link": 2, "reference": 4})

    def test_lost_heartbeat_receipt_replays_the_batch_and_recovers_the_plan(self):
        self.http.drop_ack = "host"
        reports = self.once()
        first, retry = self.http.requests[:2]
        self.assertIn("host", reports[0])
        self.assertNotEqual(first[0], retry[0])
        self.assertEqual(first[1:], retry[1:])
        self.assertEqual(self.http.replies[0]["tasks"], self.http.replies[1]["tasks"])
        self.assertTrue(any("fast" in packet.get("links", {}) for packet in reports[2:]))
        self.assertEqual(self.db.execute("SELECT count(*) FROM samples WHERE kind='host'").fetchone()[0], 1)

    def test_refresh_on_live_configuration_change(self):
        with subprocess.Popen(self.command()) as agent:
            try:
                self.wait_for(lambda: len([r for r in self.http.replies if "tasks" in r]) >= 2)
                with self.db:
                    self.seed["links"][0]["mode"] = "ICMP"
                    store.save_config(self.db, self.state, dict(self.seed, revision=1))
                self.wait_for(lambda: self.db.execute("SELECT 1 FROM latest WHERE id='fast@2'").fetchone())
            finally:
                agent.terminate()
        beats = [r["tasks"] for r in self.http.replies if "tasks" in r]
        self.assertEqual(beats[1], {"unchanged": True})
        self.assertEqual(beats[2]["links"]["fast"]["version"], 2)
        paths = [urlsplit(path) for _, path, _ in self.http.requests]
        self.assertTrue(all(p.path == "/api/v1/reports" for p in paths))
        for beat in [p for p in paths if p.query][1:3]:
            self.assertEqual(parse_qs(beat.query)["known"], [beats[0]["planTag"]])
        current = self.db.execute("SELECT body FROM latest WHERE id='fast@2'").fetchone()
        self.assertEqual(json.loads(current[0])["packetLoss"], 0)
        self.assertTrue(self.db.execute("SELECT 1 FROM samples WHERE id='fast@1'").fetchone())

    def wait_for(self, condition):
        deadline = time.monotonic() + 8
        while not condition():
            self.assertLess(time.monotonic(), deadline, "agent polling timed out")
            time.sleep(0.02)

    def test_rejected_batch_and_no_redirect(self):
        self.http.redirect = True
        self.once("client", failed=True)
        self.assertEqual(len(self.http.requests), 1)
        self.http.redirect = False
        with self.db:
            self.seed["links"].append(dict(self.seed["links"][0], id="reject", standalone=True))
            store.save_config(self.db, self.state, dict(self.seed, revision=1))
        reports = self.once(failed=True)
        self.assertEqual([set(r["links"]) for r in reports if "links" in r],
                         [{"fast", "reject"}, {"fast"}, {"reject"}])
        self.assertTrue(self.db.execute("SELECT 1 FROM latest WHERE id='fast@1'").fetchone())

    def certificate(self):
        self.http.context = certificates(self.state)
        return str(self.state / "root.pem")

    def test_client_proxy_get_and_tls_handshake(self):
        cert = self.certificate()
        reports = self.once("client", SSL_CERT_FILE=str(cert))
        routes = {key: sample["status"] for report in reports for key, sample in report["routes"].items()}
        self.assertEqual(routes, {"proxy": "ok", "tunnel": "ok"})
        self.assertEqual(self.http.gets, ["http://127.0.0.1:1/example?x=y"])
        self.assertEqual(self.http.tunnels, [("127.0.0.1:1", b"")])

    def test_direct_https_with_hashed_ca_directory(self):
        self.certificate()
        trust = self.state / "trust"
        self.http.socket = self.http.context.wrap_socket(self.http.socket, server_side=True)
        self.url = self.url.replace("http:", "https:")
        self.once(failed=True, SSL_CERT_DIR=str(self.state))
        self.once(failed=True, SSL_CERT_DIR=str(trust), SSL_CERT_FILE=str(self.state / "missing"))
        self.assertEqual(self.http.requests, [])
        self.http.drop_ack = "host"
        reports = self.once(SSL_CERT_DIR=os.pathsep.join(["/etc/ssl/certs", str(trust)]))
        self.assertIn("host", reports[0])
        self.assertEqual(self.http.requests[0][1:], self.http.requests[1][1:])
        self.assertTrue(any("references" in report for report in reports))

    def test_wrong_https_identity_rejected_before_reporting(self):
        context = certificates(self.state, "DNS:other.invalid")
        self.http.socket = context.wrap_socket(self.http.socket, server_side=True)
        self.url = self.url.replace("http:", "https:")
        self.once(failed=True, SSL_CERT_DIR=str(self.state / "trust"))
        self.once(failed=True, SSL_CERT_FILE=str(self.state / "root.pem"))
        self.assertEqual(self.http.requests, [])

    def test_tls_control_over_socks5h(self):
        self.socks_control(SSL_CERT_FILE=self.certificate())

    def test_tls_control_over_socks5h_with_ca_directory(self):
        self.certificate()
        self.socks_control(SSL_CERT_DIR=str(self.state / "trust"))

    def socks_control(self, **trust):
        self.url = f"https://localhost:{self.http.server_port}"
        self.http.app.hosts.add(urlsplit(self.url).netloc)
        with socket.socket() as proxy:
            proxy.bind(("127.0.0.1", 0))
            proxy.listen()
            proxy.settimeout(5)
            env = dict(os.environ, **trust,
                       LINKSCOPE_CONTROL_PROXY=f"socks5h://127.0.0.1:{proxy.getsockname()[1]}")
            with subprocess.Popen([*self.command(), "--once"], env=env) as agent:
                with proxy.accept()[0] as connection:
                    connection.settimeout(5)
                    self.assertEqual(connection.recv(3, socket.MSG_WAITALL), b"\x05\x01\x00")
                    connection.sendall(b"\x05\x00")
                    # A SOCKS domain request lets the proxy resolve the control hostname.
                    target = b"\x05\x01\x00\x03\x09localhost" + self.http.server_port.to_bytes(2, "big")
                    self.assertEqual(connection.recv(len(target), socket.MSG_WAITALL), target)
                    connection.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
                    with self.http.context.wrap_socket(connection, server_side=True) as tls:
                        Handler(tls, tls.getpeername(), self.http)
                self.assertEqual(agent.wait(timeout=5), 0)
        self.assertTrue(any("references" in json.loads(raw) for _, _, raw in self.http.requests))


if __name__ == "__main__":
    unittest.main()
