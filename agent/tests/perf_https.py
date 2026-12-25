"""Linux HTTPS probe benchmark, using only temporary state and loopback sockets.

Run each release binary separately, e.g.
    python3 agent/tests/perf_https.py target/release/linkscope-agent --seconds 135
Use --bundle to explicitly preload the full CA file, --close to force reconnects,
or --private-libs to measure without sharing OpenSSL pages with the Python mock.
"""

import argparse
import json
import os
import shutil
import socketserver
import ssl
import subprocess
import tempfile
import threading
import time
from collections import Counter
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from https_fixture import certificates


class Panel(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        report = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.connections.add(self.client_address)
        reply = {"accepted": True}
        for field in ("host", "links", "references"):
            if field in report:
                self.server.counts[field] += 1
        for field in ("links", "references"):
            self.server.successes.update(key for key, sample in report.get(field, {}).items()
                                         if sample.get("latency") is not None)
        if "host" in report:
            known = parse_qs(urlsplit(self.path).query).get("known")
            reply["tasks"] = {"unchanged": True} if known == ["known"] else self.server.plan
        data = json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        if self.server.close_after:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)


class Target(socketserver.BaseRequestHandler):
    def handle(self):
        pass


@contextmanager
def running(server):
    with server:
        thread = threading.Thread(target=server.serve_forever, args=(0.1,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def sample(pid):
    proc = Path(f"/proc/{pid}")
    stats = {line.split(":")[0]: int(line.split()[1])
             for line in (proc / "smaps_rollup").read_text().splitlines()[1:]}
    pss_by_mapping = Counter()
    name = "anon"
    for line in (proc / "smaps").read_text().splitlines():
        fields = line.split()
        if fields[0] == "Pss:":
            pss_by_mapping[name] += int(fields[1])
        elif "-" in fields[0] and fields[0][0] in "0123456789abcdef":
            name = Path(fields[5]).name if len(fields) > 5 else "anon"
    ticks = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    return dict(pss=stats["Pss"], private=stats["Private_Dirty"] + stats["Private_Clean"],
                anon=stats["Pss_Anon"], shared=stats["Shared_Clean"] + stats["Shared_Dirty"],
                rss=stats["Rss"], pss_by_mapping=pss_by_mapping,
                cpu_ms=(int(ticks[11]) + int(ticks[12])) * 1000 // os.sysconf("SC_CLK_TCK"))


def environment(args, root):
    env = {k: v for k, v in os.environ.items()
           if not k.lower().endswith("_proxy") and not k.startswith(("SSL_", "LINKSCOPE_"))}
    paths = ssl.get_default_verify_paths()
    if args.bundle:
        trust = root / "bundle.pem"
        trust.write_bytes(Path(paths.openssl_cafile).read_bytes() + b"\n" + (root / "root.pem").read_bytes())
        env["SSL_CERT_FILE"] = str(trust)
    else:
        env["SSL_CERT_DIR"] = os.pathsep.join([str(root / "trust"), paths.openssl_capath])
    if args.private_libs:
        # Separate inodes ensure the probe bears the full PSS of its OpenSSL pages.
        libs = root / "libs"
        libs.mkdir()
        for line in subprocess.check_output(["ldd", args.binary], text=True).splitlines():
            fields = line.split()
            if fields[0].startswith(("libcrypto.so", "libssl.so")):
                shutil.copyfile(fields[2], libs / fields[0])
        assert len(list(libs.iterdir())) == 2, "expected dynamically linked OpenSSL"
        env["LD_LIBRARY_PATH"] = os.pathsep.join(filter(None, (str(libs), env.get("LD_LIBRARY_PATH"))))
    return env


def run(args, root, target):
    (root / "token").write_text("temporary")
    context = certificates(root)
    env = environment(args, root)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Panel)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    server.connections, server.counts, server.successes = set(), Counter(), Counter()
    server.close_after = args.close
    server.plan = {
        "links": {k: dict(mode="TCP", host="127.0.0.1", port=target.server_address[1],
                          version=1, observer="edge", target=k) for k in ["hop1", "hop2"]},
        "references": {"zj-" + k: dict(mode="ICMP", host="127.0.0.1", region="Zhejiang", provider=p)
                       for k, p in [("ct", "Telecom"), ("cu", "Unicom")]},
        "routes": {}, "planTag": "known",
    }
    url = f"https://127.0.0.1:{server.server_port}"
    command = [args.binary, "--url", url, "--id", "edge", "--token-file", root / "token", "--nic", "lo"]
    with running(server), subprocess.Popen(command, env=env) as agent:
        try:
            started = time.monotonic()
            while (remaining := args.seconds - (time.monotonic() - started)) > 0:
                time.sleep(min(5, remaining))
                assert agent.poll() is None
                print(json.dumps(dict(t=round(time.monotonic() - started, 2), **sample(agent.pid),
                                      **server.counts, connections=len(server.connections))), flush=True)
            assert server.counts["host"] >= args.seconds // 5
            for key in [*server.plan["links"], *server.plan["references"]]:
                assert server.successes[key] >= max(1, args.seconds // 30), (key, server.successes)
        finally:
            agent.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument("--seconds", type=int, default=135)
    parser.add_argument("--bundle", action="store_true")
    parser.add_argument("--close", action="store_true")
    parser.add_argument("--private-libs", action="store_true")
    with tempfile.TemporaryDirectory() as tmp, running(socketserver.TCPServer(("127.0.0.1", 0), Target)) as tcp:
        run(parser.parse_args(), Path(tmp), tcp)
