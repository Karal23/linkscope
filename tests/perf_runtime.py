"""Linux loopback benchmark. All processes use independent copies of one synthetic fixture."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from http.client import HTTPConnection
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "backend"))
import store

HOSTS = ["edge", "east", "relay", "west", "north"]
PAIRS = [(0, 2), (2, 5), (1, 3), (1, 4), (3, 5), (4, 5)]
ROUTES = [(0,), (0, 1), (2,), (2, 4), (3,), (3, 5)]
IDS = HOSTS + ["exit"]
CARRIERS = {"zj-ct": "Telecom", "zj-cu": "Unicom"}


def host(tick):
    return dict(
        nic="eth0",
        cpu=tick % 29,
        ram=23,
        disk=31,
        up=(tick % 17) / 9,
        down=(tick % 83) / 7,
        txBytes=10**10 + tick * 32000,
        rxBytes=10**10 + tick * 64000,
        boot=1700000000000,
        cores=2,
        kernel="6.1.0-28-amd64",
        os="Debian GNU/Linux 12 (bookworm)",
        processor="Synthetic Linux CPU",
        arch="x86_64",
        virt="kvm",
        tcp=37,
        udp=4,
        procs=105,
        ramUsed=0.25,
        memoryGiB=1.0,
        diskUsed=6.1,
        diskGiB=20.0,
        version="linkscope/2",
    )


def measurements(name, tick):
    links = {
        f"l{i}": dict(
            observer=name, target=IDS[b], version=1, tcpTimeout=0, failureRate=0, latency=10 + i + tick % 7
        )
        for i, (a, b) in enumerate(PAIRS)
        if IDS[a] == name
    }
    packet = {"links": links}
    if name in HOSTS[:2]:
        packet["references"] = {
            k: dict(region="Zhejiang", provider=v, mode="ICMP", packetLoss=0, latency=5 + tick % 13)
            for k, v in CARRIERS.items()
        }
    return packet


def seed(path, end):
    nodes = [
        dict(id=k, name=k, kind="shared" if k == "exit" else "agent", usedGiB=0, address="127.0.0.1", port=1)
        for k in IDS
    ]
    links = [
        {"id": f"l{i}", "name": f"Link {i}", "from": IDS[a], "to": IDS[b], "mode": "TCP", "observer": IDS[a]}
        for i, (a, b) in enumerate(PAIRS)
    ]
    routes = [
        dict(id=f"r{i}", name=f"Route {i}", entry=IDS[PAIRS[tail[0]][0]], tail=[f"l{j}" for j in tail])
        for i, tail in enumerate(ROUTES)
    ]
    cfg = path.parent / "topology.json"
    cfg.write_text(json.dumps(dict(nodes=nodes, links=links, routes=routes)))
    store.init(path, cfg)

    def samples():
        for tick in range(-7 * 17280, 0, 6):
            stamp = end + tick * 5000
            for name in HOSTS:
                packet = measurements(name, tick)
                for key, v in packet["links"].items():
                    yield "link", key + "@1", stamp, json.dumps(v)
                for key, v in packet.get("references", {}).items():
                    yield "reference", f"{name}/{key}-icmp", stamp, json.dumps(v)
            if tick < -17340:
                continue
            for j in range(6):
                at = stamp + j * 5000
                value = json.dumps(host(tick + j), separators=(",", ":"))
                for name in HOSTS:
                    yield "host", name, at, value
                yield "summary", "all", at, '{"upload":10,"download":20}'
                for r in routes:
                    v = dict(
                        segmentSum=21, upload=None, estimates={f"{r['entry']}/{k}-icmp": 36 for k in CARRIERS}
                    )
                    yield "summary", r["id"] + "@1", at, json.dumps(v)

    with closing(store.connect(path)) as db, db:
        db.executemany("INSERT INTO samples VALUES(?,?,?,?)", samples())
        db.commit()
        db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        print("fixture rows", db.execute("SELECT count(*) FROM samples").fetchone()[0], flush=True)


def dials():
    for name in HOSTS:
        yield f"host&id={name}&minutes=1440&step=300"
    for step in ("", "&step=300"):
        for i in range(len(PAIRS)):
            yield f"link&id=l{i}&version=1&minutes=1440{step}"
        for name in HOSTS[:2]:
            for key in CARRIERS:
                yield f"reference&id={name}/{key}-icmp&minutes=1440{step}"
    for i, tail in enumerate(ROUTES):
        for key in CARRIERS:
            yield f"summary&id=r{i}&version=1&carrier={IDS[PAIRS[tail[0]][0]]}/{key}-icmp&minutes=60"


def counters(pid, state):
    proc = Path(f"/proc/{pid}")
    ticks = sum(map(int, (proc / "stat").read_text().split()[13:15]))
    io = dict(line.split(": ") for line in (proc / "io").read_text().splitlines())
    pss = next(
        int(line.split()[1])
        for line in (proc / "smaps_rollup").read_text().splitlines()
        if line.startswith("Pss:")
    )
    return dict(
        cpu=ticks / os.sysconf("SC_CLK_TCK"),
        written=int(io["write_bytes"]),
        cancelled=int(io["cancelled_write_bytes"]),
        rchar=int(io["rchar"]),
        pss=pss,
        wal=(state / "linkscope.sqlite3-wal").stat().st_size,
        db=(state / "linkscope.sqlite3").stat().st_size,
    )


def compare_plans(state, end):
    """Isolate host aggregation from rollups, network requests and checkpoints."""
    start = end - 86_400_000
    fields = "avg(json_extract(body,'$.up')),avg(json_extract(body,'$.down'))"
    source = "FROM samples WHERE kind='host' AND id='edge' AND at>? AND at<=?"
    group = f"SELECT min(287,(at-?)/300000) slot,{fields} {source} GROUP BY slot"
    scan = f"SELECT count(*),{fields} {source}"
    with closing(store.connect(state)) as db, db:
        db.execute("BEGIN")
        print("SQLite", db.execute("SELECT sqlite_version()").fetchone()[0])

        def measure(label, sql, args):
            plan = [row[3] for row in db.execute("EXPLAIN QUERY PLAN " + sql, args[0])]
            a = counters(os.getpid(), state)
            rows = [tuple(row) for params in args for row in db.execute(sql, params)]
            b = counters(os.getpid(), state)
            print(label, plan, {k: b[k] - a[k] for k in ("written", "cancelled", "wal", "db")})
            return rows

        grouped = measure("group", group, [(start + 1, start, end)])
        ranges = measure("ranges", scan, [(t, t + 300_000) for t in range(start, end, 300_000)])
        assert grouped == [(i, up, down) for i, (n, up, down) in enumerate(ranges) if n]


class Panel:
    def __init__(self, stack, binary, state, mode):
        self.mode = mode
        self.state = state
        self.label = binary.name + "/" + mode
        env = {k: v for k, v in os.environ.items() if not k.startswith("LINKSCOPE_")}
        env.update(LINKSCOPE_FIXED_INGRESS="zhejiang", SQLITE_TMPDIR=str(state))
        # Different inodes avoid sharing the executable's PSS between modes.
        exe = state / "run"
        shutil.copyfile(binary, exe)
        exe.chmod(0o700)
        self.process = subprocess.Popen(
            [exe, "--port", "0", "--state", state], cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True
        )
        stack.callback(self.process.wait, 10)
        stack.callback(self.process.terminate)
        self.port = int(self.process.stdout.readline().strip().rstrip("/").split(":")[-1])
        self.values = []
        self.histories = []
        self.minute = None
        self.plan = {}

    def api(self, path, packet=None):
        headers = {}
        if packet:
            token = (self.state / "tokens" / packet["reporter"]).read_text()
            headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
        with closing(HTTPConnection("127.0.0.1", self.port, timeout=10)) as h:
            h.request(
                "POST" if packet else "GET",
                "/api/v1/" + path,
                json.dumps(packet) if packet else None,
                headers,
            )
            r = h.getresponse()
            data = json.loads(r.read())
            assert r.status == 200, (path, r.status, data)
            return data

    def read(self, key, stamp):
        start = time.monotonic()
        data = self.api(f"history?resolution=dial&kind={key}&end={stamp}")
        delta = (stamp + 59999) // 60000 * 60000 - data["end"]
        assert delta in (0, 60000), (key, delta)
        self.histories.append((1000 * (time.monotonic() - start), delta))

    def tick(self, tick, stamp):
        for name in HOSTS:
            tag = self.plan.get(name, "")
            obj = self.api("reports?tasks=1&known=" + tag, dict(reporter=name, at=stamp, host=host(tick)))
            if tag:
                assert obj["tasks"]["unchanged"]
            else:
                self.plan[name] = obj["tasks"]["planTag"]
            if tick % 6 == 0:
                self.api("reports", dict(reporter=name, at=stamp + 1, **measurements(name, tick)))
        if self.mode == "reports":
            return
        snapshot = self.api("state?trend=all")
        assert len(snapshot["links"]) == 10
        if self.mode == "state" or self.mode == "warm" and tick:
            return
        if self.minute != stamp // 60000:
            self.minute = stamp // 60000
            # Current overview or recently visited nodes and routes.
            keys = list(dials())
            if self.mode == "browse":
                keys = [keys[i] for i in (5, 6, 11, 27)]
            with ThreadPoolExecutor(4) as pool:
                list(pool.map(lambda k: self.read(k, stamp), keys))

    def report(self):
        a, b = self.values[0], self.values[-1]
        peaks = [100 * (v["cpu"] - u["cpu"]) / 5 for u, v in zip(self.values, self.values[5:])]
        initial = 4 if self.mode == "browse" else len(list(dials()))
        repeat = sorted(x for x, _ in self.histories[initial:])
        out = {k: round((b[k] - a[k]) / 1048576, 3) for k in ("written", "cancelled", "db", "rchar")}
        out.update(
            steady_peak5_pct=round(max(peaks[5:], default=0), 2),
            steady_cpu_s=round(b["cpu"] - self.values[5]["cpu"], 2),
            cpu_s=round(b["cpu"] - a["cpu"], 3),
            peak5_pct=round(max(peaks), 2),
            peak_pss_mib=round(max(x["pss"] for x in self.values) / 1024, 2),
            peak_wal_mib=round(max(x["wal"] for x in self.values) / 1048576, 2),
            histories=len(self.histories),
            previous_minute=sum(bool(delta) for _, delta in self.histories),
            warm_p95_ms=round(repeat[int(len(repeat) * 0.95)], 2) if repeat else None,
            cold_cpu_s=round(self.values[5]["cpu"] - a["cpu"], 2),
        )
        print(self.label, json.dumps(out), flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binaries", nargs="*", type=Path)
    p.add_argument("--plans", action="store_true", help="compare 24h SQLite query plans on the fixture")
    p.add_argument("--seconds", type=int, default=110)
    p.add_argument(
        "--modes",
        nargs="+",
        choices=["reports", "state", "browse", "warm", "hot"],
        default=["reports", "browse", "hot"],
    )
    args = p.parse_args()
    if not args.plans and not args.binaries:
        p.error("provide server binaries or --plans")
    if args.seconds < 5:
        p.error("--seconds must cover at least one 5-second sample")
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = Path(tmp)
        now = int(time.time() * 1000)
        seed(root / "base", now)
        if args.plans:
            compare_plans(root / "base", now)
            if not args.binaries:
                return
        panels = []
        for binary in args.binaries:
            for mode in args.modes:
                state = root / str(len(panels))
                shutil.copytree(root / "base", state)
                panels.append(Panel(stack, binary, state, mode))
        with ThreadPoolExecutor(len(panels)) as pool:
            start = time.monotonic()
            for i in range(args.seconds + 1):
                time.sleep(max(0, start + i - time.monotonic()))
                stamp = int(time.time() * 1000)
                for panel in panels:
                    panel.values.append(counters(panel.process.pid, panel.state))
                if i % 5 == 0 and i < args.seconds:
                    jobs = [pool.submit(s.tick, i // 5, stamp) for s in panels]
                    for job in jobs:
                        job.result()
                if i and i % 5 == 0:
                    print(
                        time.strftime("%H:%M:%S"),
                        i,
                        *(round(x.values[-1]["cpu"] - x.values[-6]["cpu"], 2) for x in panels),
                        flush=True,
                    )
        for panel in panels:
            panel.report()


if __name__ == "__main__":
    main()
