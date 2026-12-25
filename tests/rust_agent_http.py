"""After cargo build --workspace run python3 tests/rust_agent_http.py on Linux with ping."""

import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import tempfile
import time
import unittest
from urllib.request import ProxyHandler, Request, build_opener


BIN = Path(__file__).resolve().parents[1] / "target/debug"
ENV = {k: v for k, v in os.environ.items() if not k.startswith("LINKSCOPE_") and not k.lower().endswith("_proxy")}


def topology(port):
    return {
        "nodes": [
            dict(id="left", name="Left", kind="shared", address="127.0.0.1", port=port),
            dict(id="edge", name="Edge", kind="agent", usedGiB=0),
            dict(id="right", name="Right", kind="shared", address="127.0.0.1"),
        ],
        "links": [
            {"id": "a", "name": "A", "from": "left", "to": "edge", "mode": "TCP", "observer": "edge"},
            {"id": "b", "name": "B", "from": "edge", "to": "right", "mode": "ICMP", "observer": "edge"},
        ],
        "routes": [dict(id="pair", name="Pair", entry="left", tail=["a", "b"])],
    }


class RustAgentHTTP(unittest.TestCase):
    def start(self, binary, *args):
        process = subprocess.Popen([BIN / binary, *args], env=ENV, text=True, stdout=subprocess.PIPE)
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.wait, 5)
        self.addCleanup(process.terminate)
        return process

    def start_panel(self, config):
        self.http = build_opener(ProxyHandler({}))
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        state = Path(temp.name)
        seed = state / "seed.json"
        seed.write_text(json.dumps(config))
        panel = self.start("linkscope-server", "--port", "0", "--state", state, "--initial-config", seed)
        self.assertTrue(select.select([panel.stdout], [], [], 10)[0], "server startup timeout")
        line = panel.stdout.readline().strip()
        match = re.fullmatch(r"EPICYCLE http://localhost:(\d+)/", line)
        self.assertIsNotNone(match, line)
        self.origin = f"http://127.0.0.1:{match[1]}"
        return state / "tokens"

    def api(self, path, data=None):
        req = Request(self.origin + "/api/v1/" + path)
        if data is not None:
            req = Request(req.full_url, method="PUT", data=json.dumps(data).encode(), headers={
                "Origin": self.origin, "X-Linkscope-Admin": "1", "Content-Type": "application/json",
            })
        with self.http.open(req, timeout=3) as response:
            return json.load(response)

    def measured(self, revision):
        deadline = time.monotonic() + 9
        while time.monotonic() < deadline:
            self.assertIsNone(self.agent.poll(), "agent exited")
            state = self.api("state")
            links = {link["id"]: link for link in state["links"]}
            if links["a"]["version"] == revision and state["summaries"]["pair"]["segmentSum"] is not None:
                return state, links
            time.sleep(0.1)
        self.fail(f"revision {revision} did not produce both loopback measurements: {links}")

    def test_rewire_while_running(self):
        target = socket.socket()
        self.addCleanup(target.close)
        target.bind(("127.0.0.1", 0))
        target.listen()
        tokens = self.start_panel(topology(target.getsockname()[1]))
        self.agent = self.start("linkscope-agent", "--id", "edge", "--nic", "lo", "--url", self.origin,
                                "--token-file", tokens / "edge")
        initial, links = self.measured(1)
        host = next(node for node in initial["nodes"] if node["id"] == "edge")
        self.assertEqual(host["state"], "online")
        self.assertEqual(host["reading"]["nic"], "lo")
        self.assertGreater(host["reading"]["boot"], 0)
        self.assertEqual(links["a"]["reading"]["tcpTimeout"], 0)
        self.assertEqual(links["b"]["reading"]["packetLoss"], 0)
        self.assertAlmostEqual(initial["summaries"]["pair"]["segmentSum"],
                               sum(links[k]["reading"]["latency"] for k in ("a", "b")))

        config = self.api("config")
        next(link for link in config["links"] if link["id"] == "a")["mode"] = "ICMP"
        self.assertEqual(self.api("config", config)["revision"], 2)
        self.assertIsNone(self.api("state")["summaries"]["pair"]["segmentSum"])
        updated, changed = self.measured(2)
        self.assertGreater(self.api("health")["lastReport"], host["last"])
        self.assertEqual(changed["a"]["reading"]["packetLoss"], 0)
        self.assertEqual(changed["b"]["last"], links["b"]["last"])
        self.assertEqual(updated["summaries"]["pair"]["version"], 2)

        versions = self.api("versions?kind=link&id=a")
        self.assertEqual([(v["version"], v["mode"]) for v in versions], [(2, "ICMP"), (1, "TCP")])
        archive = self.api("history?kind=link&id=a&version=1&minutes=5&resolution=samples")
        self.assertEqual([p["v"]["tcpTimeout"] for p in archive if p["v"]], [0])

    def test_simulated_preview(self):
        config = json.loads((BIN.parents[1] / "examples/topology.json").read_text())
        tokens = self.start_panel(config)
        command = [BIN / "linkscope-agent", "--simulate", "--tokens", tokens, "--once", "--url"]
        subprocess.run([*command, self.origin], env=ENV, timeout=10, check=True)
        state = self.api("state")
        expected = {n["id"] for n in config["nodes"] if n.get("source") == "simulated"}
        online = {n["id"] for n in state["nodes"] if n["state"] == "online"}
        self.assertEqual(online, expected)
        self.assertGreater(state["summaries"]["hk-main"]["segmentSum"], 0)
        self.assertGreater(state["summaries"]["hk-main"]["upload"], 0)
        self.assertTrue(any(n["id"].startswith("peer-") for n in state["nodes"]))
        access = {route: link for link in state["links"] for route in link.get("traffic", {})}
        self.assertEqual(access["hk-main"]["sourceIp"], "192.0.2.18")
        self.assertEqual(access["hk-backup"]["sourceIp"], "2001:db8:32::54")
        self.assertEqual(access["us-direct"]["mode"], "ICMP")
        self.assertTrue(147 <= access["us-direct"]["reading"]["latency"] <= 160)


if __name__ == "__main__":
    unittest.main()
