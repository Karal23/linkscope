import calendar
import hashlib
import ipaddress
import json
import math
import re
import secrets
import sqlite3
import time
from datetime import date, datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit

import tasks

GIB = 1024**3
DAY = 86_400_000
PRESENCE_DAYS = 30
UTC8_MINUTES = 8 * 60
FRESH = 15_000
COLORS = ("mint", "blue", "violet", "rose", "neutral")
KINDS = ("agent", "ingress", "ping", "shared")
EMPTY = {"nodes": [], "links": [], "routes": []}


def now_ms():
    return time.time_ns() // 1_000_000


def local_minute(at):
    return at // 60_000 + UTC8_MINUTES


class Invalid(ValueError):
    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


def check(ok, message, status=400):
    if not ok:
        raise Invalid(message, status)


def number(value, label, high=1e15):
    check(type(value) in (int, float) and math.isfinite(value) and 0 <= value <= high, f"Invalid value for {label}")
    return value


def word(value, label, limit=120):
    check(isinstance(value, str) and 0 < len(value.strip()) <= limit, f"Enter a valid {label}")
    return value.strip()


def choice(value, allowed, label):
    check(value in allowed, f"Invalid {label} option")
    return value


def obj(value, label):
    check(isinstance(value, dict), f"Invalid {label} format")
    return value


def items(value, label, limit=256):
    check(isinstance(value, list) and len(value) <= limit, f"Invalid {label} list")
    return value


def host_address(value):
    if value is None or value == "":
        return None
    value = word(value, "probe address", 253)
    try:
        addr = ipaddress.ip_address(value)
        check("%" not in value, "Remove the scope ID from the probe address")
        return str(addr)
    except ValueError:
        pass
    labels = value.rstrip(".").split(".")
    check(
        all(re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", label) for label in labels),
        "Enter one IP address or hostname",
    )
    return value.lower()


def test_address(value, proxy=False):
    if value is None or value == "":
        return None
    value = word(value, "test proxy" if proxy else "HTTP 204 URL", 1024)
    try:
        url = urlsplit(value)
        port = url.port
        check(
            url.scheme in (("http",) if proxy else ("http", "https"))
            and url.hostname
            and url.username is None
            and url.password is None
            and not url.fragment
            and (not proxy or (url.path in ("", "/") and not url.query))
            and (port is None or port > 0)
            and not re.search(r"[\s\x00-\x1f\x7f]", value),
            "Enter a valid HTTP proxy or HTTP(S) 204 test URL",
        )
        host_address(url.hostname)
    except ValueError:
        raise Invalid("Invalid test URL")
    return value.rstrip("/") if proxy else value


def validated_config(raw):
    obj(raw, "topology")
    groups = {}
    for group in EMPTY:
        values = {}
        for item in items(raw.get(group), group):
            obj(item, group)
            key = item.get("id")
            check(
                isinstance(key, str)
                and re.fullmatch(r"[a-z][a-z0-9_-]{0,39}", key)
                and not key.startswith("peer-")
                and key not in ("all", "client"),
                "Start the ID with a lowercase letter. Use lowercase letters, digits, hyphens or underscores.",
            )
            check(key not in values, f"Duplicate ID {key}")
            values[key] = {
                "id": key,
                "name": word(item.get("name"), "name", 64),
                "tone": choice(item.get("tone", "mint"), COLORS, "color"),
            }
            v = values[key]
            if group == "nodes":
                kind = choice(item.get("kind"), KINDS, "node type")
                cc = item.get("countryCode") or ""
                check(
                    isinstance(cc, str) and (not cc or re.fullmatch(r"[A-Za-z]{2}", cc)),
                    "Enter a two-letter country or region code",
                )
                v.update(
                    kind=kind,
                    countryCode=cc.upper(),
                    icon=choice(
                        item.get("icon", "server"), ("globe", "server", "router", "relay", "home"), "icon"
                    ),
                    place=word(item.get("place") or "Unknown", "region", 60),
                    provider=word(item.get("provider") or "Unknown", "provider", 64),
                    role=word(item.get("role") or "Node", "role", 40),
                    source=choice(item.get("source", "system"), ("system", "simulated"), "report source")
                    if kind == "agent"
                    else None,
                    direction=choice(
                        item.get("direction", "both"),
                        ("up", "down", "both", "max") + (("single",) if kind == "shared" else ()),
                        "billing direction",
                    ),
                )
                port = item.get("port")
                day = item.get("resetDay")
                check(day is None or (type(day) is int and 1 <= day <= 31), "Choose a monthly reset day from 1 to 31")
                v["resetDay"] = day
                expiry = item.get("expiresOn")
                if expiry not in (None, ""):
                    try:
                        parsed = date.fromisoformat(expiry)
                    except (TypeError, ValueError):
                        parsed = None
                    check(parsed and parsed.isoformat() == expiry, "Enter a valid expiry date (YYYY-MM-DD)")
                    v["expiresOn"] = expiry
                months = item.get("billingMonths")
                if months not in (None, ""):
                    check(type(months) is int and 1 <= months <= date.max.year * 12, "Enter a valid term in whole months")
                    v["billingMonths"] = months
                check(port is None or (type(port) is int and 1 <= port <= 65535), "Enter a TCP port from 1 to 65535")
                v.update(address=host_address(item.get("address")), port=port)
                for field in ("quotaGiB", "usedGiB"):
                    v[field] = None if item.get(field) is None else number(item[field], field, 1e8)
                unlimited = item.get("unlimited", False)
                check(type(unlimited) is bool, "Invalid unlimited traffic setting")
                if unlimited:
                    check(v["quotaGiB"] is None, "An unlimited node cannot have a traffic cap")
                    v["unlimited"] = True
            elif group == "links":
                a, b, mode, observer = (item.get(f) for f in ("from", "to", "mode", "observer"))
                nodes = groups["nodes"]
                check(
                    isinstance(a, str) and isinstance(b, str) and a in nodes and b in nodes and a != b,
                    f"Select two different nodes for the link “{v['name']}”",
                )
                choice(mode, (None, "ICMP", "TCP"), "measurement method")
                if mode:
                    check(
                        observer in (a, b) and nodes[observer]["kind"] == "agent",
                        f"Select a host probe at one end of the link “{v['name']}”",
                    )
                standalone = item.get("standalone")
                check("standalone" not in item or type(standalone) is bool, "Invalid standalone measurement setting")
                v.update(
                    {
                        "standalone": standalone,
                        "from": a,
                        "to": b,
                        "mode": mode,
                        "observer": observer if mode else None,
                        "service": word(item.get("service") or "Connection", "link type", 64),
                    }
                )
            else:
                entry = item.get("entry")
                check(isinstance(entry, str) and entry in groups["nodes"], f"The entry node for “{v['name']}” does not exist")
                tail, current, seen = [], entry, {entry}
                for link_id in items(item.get("tail"), "route segment", 64):
                    link = groups["links"].get(link_id) if isinstance(link_id, str) else None
                    check(
                        link and link["from"] == current and link["to"] not in seen,
                        f"Connect the links in “{v['name']}” in order without repeating a node",
                    )
                    tail.append(link_id)
                    current = link["to"]
                    seen.add(current)
                check(type(item.get("test", False)) is bool, "Invalid end-to-end test setting")
                v.update(
                    entry=entry,
                    tail=tail,
                    test=item.get("test", False),
                    testSource=choice(item.get("testSource", "system"), ("system", "simulated"), "test source"),
                    testMode=choice(item.get("testMode", "http204"), ("http204", "tls"), "end-to-end test method"),
                    testProxy=test_address(item.get("testProxy"), proxy=True),
                    testUrl=test_address(item.get("testUrl")),
                )
                if v["testMode"] == "tls" and v["testUrl"]:
                    check(urlsplit(v["testUrl"]).scheme == "https", "A TLS handshake requires an HTTPS URL")
        groups[group] = values
    referenced = {key for route in groups["routes"].values() for key in route["tail"]}
    for key, link in groups["links"].items():
        if link["standalone"] is None:
            link["standalone"] = key not in referenced
    return {k: list(v.values()) for k, v in groups.items()}


def distinct_route_tests(cfg):
    if not tasks.route_tests_enabled():
        return
    graph = tasks.mesh(cfg)
    bindings = {}
    for route in cfg["routes"]:
        if not (
            route["test"]
            and route["testSource"] == "system"
            and route.get("testProxy")
            and route.get("testUrl")
        ):
            continue
        listener = (route["testProxy"], route["testUrl"])
        path = tasks.path_key(route, graph)
        check(
            listener not in bindings or bindings[listener] == path,
            "Two paths share the same test proxy and HTTP 204 URL. Assign a unique combination to each path.",
        )
        bindings[listener] = path


def connect(state):
    db = sqlite3.connect(state / "linkscope.sqlite3", timeout=8)
    db.row_factory = sqlite3.Row
    return db


def config(db):
    row = db.execute("SELECT rev,body FROM config WHERE id=1").fetchone()
    return row["rev"], json.loads(row["body"])


def init(state, seed):
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    (state / "tokens").mkdir(mode=0o700, exist_ok=True)
    with connect(state) as db:
        db.executescript("""
          PRAGMA page_size=2048;
          PRAGMA journal_mode=WAL;
          CREATE TABLE IF NOT EXISTS config(id INTEGER PRIMARY KEY, rev INTEGER, body TEXT);
          CREATE TABLE IF NOT EXISTS samples(kind TEXT, id TEXT, at INTEGER, body TEXT, PRIMARY KEY(kind,id,at));
          CREATE INDEX IF NOT EXISTS samples_time ON samples(at);
          CREATE INDEX IF NOT EXISTS samples_kind_time ON samples(kind,at);
          CREATE TABLE IF NOT EXISTS latest(kind TEXT, id TEXT, at INTEGER, body TEXT, PRIMARY KEY(kind,id));
          CREATE TABLE IF NOT EXISTS presence(
            kind TEXT,id TEXT,day INTEGER,last INTEGER,minutes INTEGER,PRIMARY KEY(kind,id,day));
          CREATE TABLE IF NOT EXISTS monitoring(
            kind TEXT,id TEXT,first INTEGER,stop INTEGER,PRIMARY KEY(kind,id,first));
          CREATE TABLE IF NOT EXISTS receipts(id TEXT PRIMARY KEY, at INTEGER, digest TEXT);
          CREATE TABLE IF NOT EXISTS meter(id TEXT PRIMARY KEY, used REAL, tx INTEGER, rx INTEGER, boot INTEGER, nic TEXT);
          CREATE TABLE IF NOT EXISTS billing(id TEXT PRIMARY KEY, period INTEGER, tx INTEGER NOT NULL, rx INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS task_history(kind TEXT,id TEXT,version INTEGER,closed INTEGER,body TEXT,PRIMARY KEY(kind,id,version));
          CREATE TABLE IF NOT EXISTS route_bindings(id TEXT,path TEXT,proxy TEXT,PRIMARY KEY(id,path));
          CREATE TABLE IF NOT EXISTS events(at INTEGER, kind TEXT, id TEXT, text TEXT, tone TEXT);
          CREATE TABLE IF NOT EXISTS web_accounts(role TEXT PRIMARY KEY,salt BLOB NOT NULL,verifier BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS web_sessions(digest BLOB PRIMARY KEY,role TEXT NOT NULL,expires INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS privacy_key(id INTEGER PRIMARY KEY,secret BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS access_collectors(id TEXT PRIMARY KEY,routes TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS notification_state(id TEXT PRIMARY KEY,body TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS notification_jobs(
            id INTEGER PRIMARY KEY AUTOINCREMENT,incident TEXT NOT NULL,episode INTEGER NOT NULL,
            phase TEXT NOT NULL,title TEXT NOT NULL,body TEXT NOT NULL,destination TEXT NOT NULL,
            status TEXT NOT NULL,attempts INTEGER NOT NULL,created INTEGER NOT NULL,due INTEGER NOT NULL,
            sent INTEGER,message_id INTEGER,error TEXT);
          CREATE INDEX IF NOT EXISTS notification_pending ON notification_jobs(status,due);
        """)
        db.execute("BEGIN IMMEDIATE")
        db.execute("DELETE FROM latest WHERE kind='summary'")
        db.execute("INSERT OR IGNORE INTO privacy_key VALUES(1,randomblob(32))")
        if not db.execute("SELECT 1 FROM config").fetchone():
            cfg = validated_config(json.loads(Path(seed).read_text()) if seed else EMPTY)
            distinct_route_tests(cfg)
            db.execute("INSERT INTO config VALUES(1,1,?)", (json.dumps(cfg),))
            for n in cfg["nodes"]:
                db.execute(
                    "INSERT INTO meter(id,used) VALUES(?,?)",
                    (n["id"], n["usedGiB"] * GIB if n["usedGiB"] is not None else None),
                )
        revision, cfg = config(db)
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if version == 0:
            tasks.migrate(db, cfg, revision, now_ms())
        if version < 2:
            # Only the retained host samples establish known coverage on upgrade.
            db.execute("""
                INSERT OR IGNORE INTO presence
                SELECT kind,id,minute/1440,max(minute),count(DISTINCT minute)
                FROM (SELECT kind,id,at/60000+? AS minute FROM samples
                      WHERE kind IN ('host','host:system','host:simulated'))
                GROUP BY kind,id,minute/1440
            """, (UTC8_MINUTES,))
            db.execute("""
                INSERT OR IGNORE INTO monitoring
                SELECT s.kind,s.id,min(s.at)/60000+?,
                       CASE WHEN l.id IS NULL THEN max(s.at)/60000+?+1 END
                FROM samples s LEFT JOIN latest l ON l.kind='host' AND l.kind=s.kind AND l.id=s.id
                WHERE s.kind IN ('host','host:system','host:simulated')
                GROUP BY s.kind,s.id
            """, (UTC8_MINUTES, UTC8_MINUTES))
            db.execute("PRAGMA user_version=2")
        ensure_tokens(state, cfg)


def ensure_tokens(state, cfg):
    for key in ["client", *(n["id"] for n in cfg["nodes"] if n["kind"] == "agent")]:
        path = state / "tokens" / key
        if not path.exists():
            with path.open("x") as f:
                path.chmod(0o600)
                f.write(secrets.token_urlsafe(32))


def write_sample(db, kind, key, at, body, *, historical=False):
    data = json.dumps(body, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    if historical:
        result = db.execute("INSERT OR IGNORE INTO samples VALUES(?,?,?,?)", (kind, key, at, data))
        if not result.rowcount:
            existing = db.execute(
                "SELECT body FROM samples WHERE kind=? AND id=? AND at=?", (kind, key, at)
            ).fetchone()
            check(json.loads(existing[0]) == body, "A different measurement already exists at this time", 409)
        return
    db.execute("INSERT OR REPLACE INTO samples VALUES(?,?,?,?)", (kind, key, at, data))
    if kind == "host":
        minute = local_minute(at)
        # Host reports are strictly ordered. Repeated heartbeats in a minute count once.
        db.execute("""
            INSERT INTO presence VALUES('host',?,?,?,1)
            ON CONFLICT(kind,id,day) DO UPDATE SET last=excluded.last,minutes=minutes+1
            WHERE excluded.last>last
        """, (key, minute // 1440, minute))
        db.execute("""
            INSERT OR REPLACE INTO monitoring
            SELECT 'host',?,?,NULL WHERE NOT EXISTS
            (SELECT 1 FROM monitoring WHERE kind='host' AND id=? AND stop IS NULL)
        """, (key, minute, key))
    if kind != "summary":
        db.execute(
            "INSERT INTO latest VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET at=excluded.at,body=excluded.body",
            (kind, key, at, data),
        )


def save_config(db, state, incoming):
    obj(incoming, "configuration")
    cfg = validated_config(incoming)
    db.execute("BEGIN IMMEDIATE")
    rev, previous = config(db)
    check(rev == incoming.get("revision"), "The configuration changed elsewhere. Reload before editing.", 409)
    old = {k: {v["id"]: v for v in rows} for k, rows in previous.items()}
    new = {k: {v["id"]: v for v in rows} for k, rows in cfg.items()}
    reset = items(incoming.get("resetUsage", []), "usage adjustment")
    for key, n in new["nodes"].items():
        before = old["nodes"].get(key, {})
        if not before or before["usedGiB"] != n["usedGiB"] or key in reset:
            used = n["usedGiB"]
            db.execute(
                "INSERT INTO meter(id,used) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET used=excluded.used",
                (key, None if used is None else used * GIB),
            )
            db.execute("DELETE FROM billing WHERE id=?", (key,))
        elif n.get("resetDay") != before.get("resetDay"):
            db.execute("UPDATE billing SET period=NULL WHERE id=?", (key,))
    confirmed = items(incoming.get("bindProxy", []), "route test proxy")
    check(all(isinstance(key, str) and key in new["routes"] for key in confirmed), "Invalid test proxy binding")
    tasks.revise(db, previous, cfg, rev + 1, now_ms(), confirmed)
    distinct_route_tests(cfg)
    retired = {
        rid
        for rid, r in old["routes"].items()
        if r["testSource"] == "system"
        and (rid not in new["routes"] or new["routes"][rid]["testSource"] != "system")
    }
    if retired:
        for collector, allowed in db.execute("SELECT id,routes FROM access_collectors").fetchall():
            scope = set(json.loads(allowed))
            if scope.intersection(retired):
                db.execute(
                    "UPDATE access_collectors SET routes=? WHERE id=?",
                    (json.dumps(sorted(scope - retired)), collector),
                )
                db.execute("DELETE FROM latest WHERE kind='access' AND id=?", (collector,))
    for key, before in old["nodes"].items():
        n = new["nodes"].get(key)
        if n and (n["kind"], n["source"]) == (before["kind"], before["source"]):
            continue
        if not n:
            db.execute("DELETE FROM samples WHERE kind IN ('host','host:system','host:simulated') AND id=?", (key,))
            db.execute("DELETE FROM presence WHERE id=?", (key,))
            db.execute("DELETE FROM monitoring WHERE id=?", (key,))
        else:
            db.execute("""
                UPDATE monitoring SET stop=max(?, (SELECT at/60000+?+1 FROM latest WHERE kind='host' AND id=?))
                WHERE kind='host' AND id=? AND stop IS NULL
            """, (local_minute(now_ms()), UTC8_MINUTES, key, key))
            # Keep real readings available while a probe is detached. Each reporting
            # source gets its own history when the node switches between real and simulated.
            old_source, new_source = before["source"] or "system", n["source"] or "system"
            if old_source != new_source:
                for table in ("samples", "presence", "monitoring"):
                    db.execute(f"UPDATE {table} SET kind=? WHERE kind='host' AND id=?", ("host:" + old_source, key))
                    db.execute(f"UPDATE {table} SET kind='host' WHERE kind=? AND id=?", ("host:" + new_source, key))
        db.execute("DELETE FROM latest WHERE kind='host' AND id=?", (key,))
        db.execute("DELETE FROM events WHERE kind='host' AND id=?", (key,))
        db.execute("DELETE FROM receipts WHERE id=?", (key,))
        db.execute("UPDATE meter SET tx=NULL,rx=NULL WHERE id=?", (key,))
        if not n:
            db.execute("DELETE FROM meter WHERE id=?", (key,))
            db.execute("DELETE FROM billing WHERE id=?", (key,))
        if not n or before["kind"] == "agent":
            (state / "tokens" / key).unlink(missing_ok=True)
    ensure_tokens(state, cfg)
    db.execute("UPDATE config SET rev=?,body=? WHERE id=1", (rev + 1, json.dumps(cfg)))
    return rev + 1


def metric_values(data, fields, percent=()):
    obj(data, "sample")
    return {
        k: None if data.get(k) is None else number(data[k], k, 100 if k in percent else 1e18) for k in fields
    }


def host_sample(raw):
    data = metric_values(
        raw,
        ("cpu", "ram", "disk", "up", "down", "ramUsed", "diskUsed", "memoryGiB", "diskGiB"),
        ("cpu", "ram", "disk"),
    )
    for key in ("os", "kernel", "processor", "arch", "virt", "nic", "version"):
        data[key] = word(raw.get(key), key) if raw.get(key) is not None else None
    for key in ("boot", "cores", "txBytes", "rxBytes", "procs", "tcp", "udp"):
        value = raw.get(key)
        check(value is None or type(value) is int and 0 <= value < 2**63, f"Invalid {key}")
        data[key] = value
    return data


def link_sample(raw, mode):
    vals = metric_values(
        raw, ("latency", "packetLoss", "failureRate", "forward", "reverse"), ("packetLoss", "failureRate")
    )
    check(mode == "TCP" or vals["failureRate"] is None, "Connection failure rate requires TCP")
    check(mode == "ICMP" or vals["packetLoss"] is None, "Packet loss requires ICMP")
    if raw.get("tcpTimeout") is not None:
        value = raw["tcpTimeout"]
        check(mode == "TCP" and type(value) in (int, float) and value in (0, 100), "Invalid TCP timeout result")
        vals["tcpTimeout"] = value
    check(mode is not None or vals["latency"] is None, "Latency testing is off for this segment")
    return vals


def sessions_sample(raw, routes):
    sessions, seen = [], set()
    for s in items(raw, "client session"):
        obj(s, "client")
        try:
            ip = str(ipaddress.ip_address(s["ip"]))
            check("%" not in ip, "Invalid source IP address")
        except (KeyError, ValueError, TypeError):
            raise Invalid("Invalid source IP address")
        entry = word(s.get("entry"), "entry node")
        check((ip, entry) not in seen, "Duplicate client session")
        seen.add((ip, entry))
        mode = choice(s.get("mode"), (None, "ICMP", "TCP"), "access measurement method")
        traffic = {}
        for rid, rates in obj(s.get("traffic"), "traffic by route").items():
            check(rid in routes and routes[rid]["entry"] == entry, "The session does not match the route entry")
            traffic[rid] = None if rates is None else metric_values(rates, ("forward", "reverse"))
        check(traffic, "The session needs a route")
        sessions.append(
            dict(
                ip=ip,
                entry=entry,
                place=word(s.get("place") or "Unknown location", "region"),
                provider=word(s.get("provider") or "Unknown provider", "provider"),
                mode=mode,
                traffic=traffic,
                **link_sample(s, mode),
            )
        )
    return sessions


def billing_period(at, day):
    if day is None:
        return None
    date = datetime.fromtimestamp(at / 1000, timezone.utc)
    cutoff = min(day, calendar.monthrange(date.year, date.month)[1])
    return date.year * 12 + date.month - (date.day < cutoff)


def meter_update(db, n, h, at):
    last = db.execute("SELECT * FROM meter WHERE id=?", (n["id"],)).fetchone()
    tx, rx = h["txBytes"], h["rxBytes"]
    if tx is None or rx is None or not h["nic"] or not h["boot"]:
        return
    up = down = 0
    if last and last["tx"] is not None and h["nic"] == last["nic"]:
        same = h["boot"] == last["boot"]
        up = max(0, tx - last["tx"]) if same else tx
        down = max(0, rx - last["rx"]) if same else rx
    period = billing_period(at, n.get("resetDay"))
    previous = db.execute("SELECT period,tx,rx FROM billing WHERE id=?", (n["id"],)).fetchone()
    old_period, old_up, old_down = tuple(previous) if previous else (None, 0, 0)
    rollover = period is not None and old_period is not None and period != old_period
    if rollover:
        old_up = old_down = 0
    total_up, total_down = old_up + up, old_down + down
    delta = {
        "up": up,
        "down": down,
        "both": up + down,
        "max": max(total_up, total_down) - max(old_up, old_down),
    }[n["direction"]]
    db.execute(
        """INSERT INTO billing VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE
           SET period=excluded.period,tx=excluded.tx,rx=excluded.rx""",
        (n["id"], period, total_up, total_down),
    )
    db.execute(
        "UPDATE meter SET used=CASE WHEN ? THEN ? ELSE used+? END,tx=?,rx=?,boot=?,nic=? WHERE id=?",
        (rollover, delta, delta, tx, rx, h["boot"], h["nic"], n["id"]),
    )


def fault(s):
    return bool(s and ((s.get("packetLoss") or 0) > 0 or (s.get("failureRate") or 0) > 0))


def authenticate(state, token, reporter):
    reporter = word(reporter, "probe ID", 40)
    check(re.fullmatch(r"(?:access\.)?[a-z][a-z0-9_-]*", reporter), "Invalid probe identity", 403)
    path = state / "tokens" / reporter
    check(
        token.isascii() and path.is_file() and secrets.compare_digest(token, path.read_text().strip()),
        "Invalid probe credentials",
        403,
    )


def authorize(db, cfg, reporter, source):
    choice(source, ("system", "simulated"), "report source")
    if reporter.startswith("access."):
        row = db.execute("SELECT routes FROM access_collectors WHERE id=?", (reporter,)).fetchone()
        check(row and source == "system", "Access collector not authorized", 403)
        return set(json.loads(row[0]))
    if reporter == "client":
        return
    node = next((n for n in cfg["nodes"] if n["id"] == reporter), None)
    check(node and node["kind"] == "agent" and node["source"] == source, "This node does not accept host reports from this source", 403)


def peer_id(ip, reporter):
    return f"peer-{reporter}-{ip}" if reporter.startswith("access.") else "peer-" + ip


def result_task(db, kind, key, raw, graph, reporter, source):
    if kind == "route":
        check(tasks.route_tests_enabled(), "Route testing is disabled. Fetch the latest tasks.", 409)
    obj(raw, "measurement result")
    group = "links" if kind == "link" else "routes"
    item = graph[group].get(key)
    version = raw.get("version")
    check(type(version) is int and version > 0, "Missing measurement version. Fetch the latest tasks.", 409)
    current = item is not None and version == item["version"]
    if current:
        task = tasks.definition(kind, item, graph)
    else:
        row = db.execute(
            "SELECT body FROM task_history WHERE kind=? AND id=? AND version=?", (kind, key, version)
        ).fetchone()
        check(row, "Unknown measurement version. Fetch the latest tasks.", 409)
        task = json.loads(row["body"])
    check(task["observer"] == reporter and task["source"] == source, "This probe is not authorized for this measurement", 403)
    check(raw.get("observer") == reporter and raw.get("target") == task["target"], "Measurement direction does not match the assigned task", 409)
    check(task.get("enabled", True), "End-to-end testing is off for this route")
    return task, current


def ingest(db, state, token, report):
    obj(report, "report")
    reporter = report.get("reporter")
    authenticate(state, token, reporter)
    db.execute("BEGIN IMMEDIATE")
    _, cfg = config(db)
    graph = tasks.mesh(cfg)
    source = report.get("source", "system")
    scope = authorize(db, cfg, reporter, source)
    if scope is not None:
        check(
            "sessions" in report and not any(k in report for k in ("host", "links", "routes")),
            "Access collectors can only report their own sessions",
            403,
        )
    client = reporter == "client"
    receipt_id = "client@simulated" if client and source == "simulated" else reporter
    now = now_ms()
    at = report.get("at")
    check(type(at) is int and now - 300_000 <= at <= now + 2000, "Use a Unix timestamp in milliseconds from the last five minutes")
    digest = hashlib.sha256(json.dumps(report, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    prior = db.execute("SELECT * FROM receipts WHERE id=?", (receipt_id,)).fetchone()
    if prior and at == prior["at"] and digest == prior["digest"]:
        return
    ordered = not prior or at > prior["at"]
    current_batch = "host" in report
    if current_batch:
        check(ordered, "The timestamp must be later than the last report", 409)
    check(any(k in report for k in ("host", "links", "routes", "sessions", "references")), "No samples to save")
    if "references" in report:
        check(
            scope is None
            and not client
            and source == "system"
            and any(r["entry"] == reporter for r in cfg["routes"]),
            "Only a probe at the route entry can report regional measurements",
            403,
        )
        check(ordered, "The timestamp must be later than the last report", 409)
        current_batch = True
        readings = obj(report["references"], "regional measurement")
        fixed = tasks.fixed_ingresses()
        check(0 < len(readings) <= 12, "Invalid number of regional reference points")
        for key, sample in readings.items():
            check(isinstance(key, str) and re.fullmatch(r"[a-z0-9-]{1,32}", key), "Invalid regional reference ID")
            obj(sample, "regional reference")
            mode = choice(sample.get("mode", "TCP"), ("TCP", "ICMP"), "regional measurement method")
            region, provider = sample.get("region"), sample.get("provider")
            if fixed:
                target = fixed.get(key)
                # A probe can finish a round with the labels from its previous task plan.
                if target and region == "浙江" and (key, provider) in (("zj-ct", "电信"), ("zj-cu", "联通")):
                    region, provider = target["region"], target["provider"]
                check(
                    target
                    and mode == target["mode"]
                    and region == target["region"]
                    and provider == target["provider"],
                    "This regional reference was not assigned to this probe",
                    409,
                )
            reading = link_sample(sample, mode)
            reading.update(
                mode=mode,
                region=word(region, "reference region", 30),
                provider=word(provider, "reference provider", 40),
            )
            series = reporter + "/" + key + ("-icmp" if mode == "ICMP" else "")
            write_sample(db, "reference", series, at, reading)
    if "host" in report:
        check(not client, "Test clients cannot report host metrics", 403)
        h = host_sample(report["host"])
        meter_update(db, graph["nodes"][reporter], h, at)
        write_sample(db, "host", reporter, at, h)
    for key, raw in obj(report.get("links", {}), "segment").items():
        task, active = result_task(db, "link", key, raw, graph, reporter, source)
        s = link_sample(raw, task["mode"])
        s.update(version=task["version"], observer=reporter, target=task["target"])
        stored = tasks.series_id(key, task["version"])
        if not active:
            write_sample(db, "link", stored, at, s, historical=True)
            continue
        check(ordered, "The timestamp must be later than the last report", 409)
        current_batch = True
        old = db.execute("SELECT body FROM latest WHERE kind='link' AND id=?", (stored,)).fetchone()
        if (old or fault(s)) and fault(s) != fault(json.loads(old[0]) if old else None):
            db.execute(
                "INSERT INTO events VALUES(?,?,?,?,?)",
                (
                    at,
                    "link",
                    key,
                    ("Packet loss detected" if task["mode"] == "ICMP" else "Connection failure detected") if fault(s) else "Link quality recovered",
                    "amber" if fault(s) else "mint",
                ),
            )
        write_sample(db, "link", stored, at, s)
    if "routes" in report or "sessions" in report:
        check(client or scope is not None, "Only clients can report routes and sessions", 403)
    for key, raw in obj(report.get("routes", {}), "route").items():
        task, active = result_task(db, "route", key, raw, graph, reporter, source)
        check(ordered or not active, "The timestamp must be later than the last report", 409)
        current_batch |= active
        status = choice(raw.get("status"), ("ok", "timeout", "failed"), "request status")
        latency = number(raw.get("latency"), "end-to-end latency") if status == "ok" else None
        write_sample(
            db,
            "route",
            tasks.series_id(key, task["version"]),
            at,
            dict(
                status=status,
                latency=latency,
                source=source,
                version=task["version"],
                observer=reporter,
                target=task["target"],
            ),
            historical=not active,
        )
    if "sessions" in report:
        routes = {
            k: r
            for k, r in graph["routes"].items()
            if r["testSource"] == source and (scope is None or k in scope)
        }
        versions = obj(report.get("routeVersions"), "session route version")
        check(all(type(v) is int and v > 0 for v in versions.values()), "Invalid route version for this session")
        active_versions = {k: r["version"] for k, r in routes.items()}
        # Access reports replace a complete source snapshot. A stale empty snapshot must not clear a new one.
        sessions = sessions_sample(report["sessions"], routes) if versions == active_versions else []
        if versions == active_versions:
            check(ordered, "The timestamp must be later than the last report", 409)
            current_batch = True
            write_sample(
                db, "access", receipt_id, at, dict(sessions=sessions, source=source, routeVersions=versions)
            )
        for s in sessions:
            write_sample(
                db,
                "peer",
                peer_id(s["ip"], reporter) + "-" + s["entry"],
                at,
                {k: s[k] for k in ("latency", "packetLoss", "failureRate", "tcpTimeout") if k in s},
            )
    if current_batch:
        db.execute(
            "INSERT INTO receipts VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET at=excluded.at,digest=excluded.digest",
            (receipt_id, at, digest),
        )
