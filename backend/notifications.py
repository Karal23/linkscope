"""Confirmed incidents and a persistent, outbound-only Telegram delivery queue."""

import copy
import hashlib
import json
import os
import re
import sqlite3
import threading
from contextlib import closing
from datetime import datetime, timezone

import telegram
import tasks
from store import DAY, FRESH, billing_period, check, config, connect, now_ms, obj

DEFAULTS = {
    "enabled": False, "chatId": "", "topicId": None, "muteUntil": 0,
    "host": True, "link": True, "latency": True, "missing": True, "quota": True,
    "offlineSeconds": 60, "failureRounds": 3, "recoveryRounds": 3,
    "latencySeconds": 180, "missingSeconds": 90,
    "mutedLinks": [],
}
LIMITS = {"offlineSeconds": (30, 600), "failureRounds": (2, 10), "recoveryRounds": (2, 10),
          "latencySeconds": (60, 1800), "missingSeconds": (60, 900)}
RETENTION = 30 * DAY


class Settings:
    def __init__(self, state):
        self.path = state / "notifications.json"
        self.lock = threading.RLock()
        self.value = {**copy.deepcopy(DEFAULTS), "revision": 0, "token": ""}
        if self.path.exists():
            self.value.update(json.loads(self.path.read_text()))

    def read(self):
        with self.lock:
            return copy.deepcopy(self.value)

    def public(self):
        value = self.read()
        value["hasToken"] = bool(value.pop("token"))
        return value

    def save(self, raw):
        obj(raw, "notification settings")
        with self.lock:
            old = self.value
            check(type(raw.get("revision")) is int and raw["revision"] == old["revision"],
                  "Notification settings changed elsewhere. Reload before saving.", 409)
            value = {k: raw.get(k, old[k]) for k in DEFAULTS}
            muted = value["mutedLinks"]
            check(isinstance(muted, list) and len(muted) <= 64 and all(
                isinstance(key, str) and re.fullmatch(r"[a-z][a-z0-9_-]{0,79}", key) for key in muted),
                "Select up to 64 valid links to mute")
            value["mutedLinks"] = sorted(set(muted))
            for key in ("enabled", "host", "link", "latency", "missing", "quota"):
                check(type(value[key]) is bool, "Invalid notification setting")
            for key, (low, high) in LIMITS.items():
                check(type(value[key]) is int and low <= value[key] <= high, "Notification threshold out of range")
            chat = value["chatId"]
            check(isinstance(chat, str) and (not chat or re.fullmatch(r"-?[1-9][0-9]{4,19}", chat)),
                  "Use a numeric chat ID. Group IDs may be negative.")
            topic = value["topicId"]
            check(topic is None or (type(topic) is int and 1 <= topic <= 2**31 - 1), "Invalid topic ID")
            mute = value["muteUntil"]
            check(type(mute) is int and 0 <= mute <= now_ms() + 7 * DAY, "Mute notifications for up to seven days")
            token = raw.get("token") or old["token"]
            check(not token or telegram.valid_token(token), "Invalid bot token")
            check(not value["enabled"] or (token and chat), "Enter a bot token and chat ID first")
            value.update(token=token, revision=old["revision"] + 1)
            temporary = self.path.with_suffix(".tmp")
            fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w") as file:
                os.fchmod(file.fileno(), 0o600)
                json.dump(value, file, ensure_ascii=False)
                file.flush()
                os.fsync(file.fileno())
            temporary.replace(self.path)
            self.value = value
            return self.public()


def destination(cfg):
    return hashlib.sha256(json.dumps([cfg["token"], cfg["chatId"], cfg["topicId"]]).encode()).hexdigest()


def enabled(cfg, now):
    return cfg["enabled"] and cfg["muteUntil"] <= now


def muted_incidents(cfg):
    return {kind + ":" + key for key in cfg["mutedLinks"] for kind in ("link", "latency", "missing")}


def link_targets(db):
    cfg = config(db)[1]
    nodes = {n["id"]: n for n in cfg["nodes"]}
    used = {key for route in cfg["routes"] for key in route["tail"]}
    targets = [dict(id=link["id"], name=nodes[link["from"]]["name"] + " → " + nodes[link["to"]]["name"])
               for link in cfg["links"] if link.get("standalone") or link["id"] in used]
    entries = {route["entry"] for route in cfg["routes"]}
    for node in cfg["nodes"]:
        if node["kind"] == "agent" and node["id"] in entries:
            for carrier, target in tasks.fixed_ingresses().items():
                targets.append(dict(id=f"peer-fixed-{carrier}-{node['id']}",
                                    name=node["name"] + " → " + target["region"] + " " + target["provider"]))
    return targets


def enqueue(db, cfg, key, episode, phase, title, text, now):
    return db.execute(
        """INSERT INTO notification_jobs(incident,episode,phase,title,body,destination,status,attempts,created,due)
           VALUES(?,?,?,?,?,?,'pending',0,?,?)""",
        (key, episode, phase, title, text, destination(cfg), now, now),
    ).lastrowid


def test_message(db, settings, origin):
    cfg, now = settings.read(), now_ms()
    check(cfg["token"] and cfg["chatId"], "Save the bot token and chat ID first")
    last = db.execute("SELECT max(created) FROM notification_jobs WHERE phase='test'").fetchone()[0]
    check(last is None or now - last >= 30_000, "Wait 30 seconds before sending another test", 429)
    return enqueue(db, cfg, "test", now, "test", "Test notification",
                   "EPICYCLE · Test notification\nTelegram notifications are working.\n" + (origin or "Local dashboard"), now)


def status(db, settings):
    active = []
    for row in db.execute("SELECT body FROM notification_state"):
        state = json.loads(row[0])
        if state.get("level"):
            active.append({k: state.get(k) for k in ("title", "detail", "since", "level", "suppressed", "muted")})
    jobs = [dict(row) for row in db.execute(
        "SELECT id,title,phase,status,attempts,created,sent,error FROM notification_jobs ORDER BY id DESC LIMIT 30"
    )]
    return {"settings": settings.public(), "active": sorted(active, key=lambda s: s["since"], reverse=True),
            "deliveries": jobs, "linkTargets": link_targets(db)}


def duration(ms):
    seconds = max(0, ms // 1000)
    return f"{seconds // 3600}h {seconds % 3600 // 60}m" if seconds >= 3600 else f"{seconds // 60}m {seconds % 60}s"


class Engine:
    def __init__(self, settings, origin=None):
        self.settings, self.origin = settings, origin

    def evaluate(self, db, snap):
        cfg, now = self.settings.read(), snap["now"]
        muted_keys = muted_incidents(cfg)
        stored = {r["id"]: json.loads(r["body"]) for r in db.execute("SELECT * FROM notification_state")}
        current = {}
        nodes = {n["id"]: n for n in snap["nodes"]}
        routes = snap["routes"]

        def state(key, version=0):
            old = dict(stored.get(key, {}))
            if old.get("version") != version:
                db.execute("UPDATE notification_jobs SET status='cancelled',error='Measurement settings changed' WHERE incident=? AND status='pending'", (key,))
                old = {"version": version, "since": now, "level": 0}
            current[key] = old
            return old

        def impact(key, node=False):
            if node:
                touching = {l["id"] for l in snap["links"] if key in (l["from"], l["to"])}
                labels = [r["name"] for r in routes if key == r["entry"] or touching.intersection(r["tail"])]
            else:
                labels = [r["name"] for r in routes if key in r.get("links", r["tail"])]
            return "\nRoutes · " + ", ".join(labels) if labels else ""

        def transition(key, s, level, title, detail, suppressed=False, recover=True):
            muted = key in muted_keys
            s.update(title=title, detail=detail, suppressed=suppressed, muted=muted)
            before = s.get("level", 0)
            if level is not None:
                if level and not before:
                    s.update(level=level, since=now, announced=0, destination="", delivered=False)
                elif level:
                    s["level"] = max(before, level)
                elif before:
                    episode = s["since"]
                    delivered = db.execute(
                        "SELECT 1 FROM notification_jobs WHERE incident=? AND episode=? AND destination=? AND status IN ('sent','sending') LIMIT 1",
                        (key, episode, destination(cfg)),
                    ).fetchone()
                    db.execute("UPDATE notification_jobs SET status='cancelled',error='Recovered before delivery' WHERE incident=? AND episode=? AND status='pending'", (key, episode))
                    if (delivered or (s.get("delivered") and s.get("destination") == destination(cfg))) and enabled(cfg, now) and not suppressed and not muted and recover:
                        text = f"✅ EPICYCLE · Recovered\n{title}\nDuration · {duration(now - episode)}\n{detail}"
                        enqueue(db, cfg, key, episode, "recovery", title, self.message(text, now), now)
                    s.update(level=0, announced=0, since=now)
            if suppressed or muted:
                reason = "Link muted" if muted else "Included in the probe outage alert"
                cancelled = db.execute("UPDATE notification_jobs SET status='cancelled',error=? WHERE incident=? AND status='pending'", (reason, key)).rowcount
                if cancelled or muted:
                    s["announced"] = 0
                return
            if s.get("level") and enabled(cfg, now):
                announced = s.get("announced", 0) if s.get("destination") == destination(cfg) else 0
                if s["level"] > announced:
                    phase = "escalation" if announced else "alarm"
                    symbol = "🔴" if s["level"] >= 2 else "⚠️"
                    text = f"{symbol} EPICYCLE · {'Escalation' if announced else 'Alert'}\n{title}\n{detail}"
                    # An unsent warning is superseded by its critical escalation.
                    db.execute("UPDATE notification_jobs SET status='cancelled',error='Replaced by a newer alert' WHERE incident=? AND episode=? AND status='pending'", (key, s["since"]))
                    enqueue(db, cfg, key, s["since"], phase, title, self.message(text, now), now)
                    if s.get("destination") != destination(cfg):
                        s["delivered"] = False
                    s.update(announced=s["level"], destination=destination(cfg))

        offline = set()
        for n in nodes.values():
            if n["kind"] != "agent":
                continue
            stamp = n.get("last")
            if stamp is not None and now - stamp >= cfg["offlineSeconds"] * 1000:
                offline.add(n["id"])
            if not cfg["host"]:
                continue
            key, s = "host:" + n["id"], state("host:" + n["id"])
            level = None
            if n["id"] in offline:
                level = 2
                s.pop("goodSince", None)
            elif stamp is not None and now - stamp <= FRESH:
                since = s.setdefault("goodSince", now)
                if now - since >= 30_000:
                    level = 0
            else:
                s.pop("goodSince", None)
            detail = (
                f"No heartbeat for {duration(now - stamp)}. Host status unknown." if n["id"] in offline
                else "Heartbeats have been stable for 30 seconds." if level == 0
                else "Waiting for steady heartbeats."
            )
            transition(key, s, level, n["name"] + " · Probe unreachable", detail + impact(n["id"], True))

        for link in snap["links"]:
            if not link.get("mode") or link.get("needsAddress"):
                continue
            if not link.get("referenceId") and not (link.get("standalone") or any(link["id"] in r["tail"] for r in routes)):
                continue
            observer = nodes.get(link.get("observer"))
            if not observer or observer["kind"] != "agent":
                continue
            stamp, reading = link.get("last"), link["reading"]
            version = link.get("version", link.get("referenceId"))
            suppressed = cfg["host"] and observer["id"] in offline
            title = link["name"] if link.get("referenceId") else nodes[link["from"]]["name"] + " → " + nodes[link["to"]]["name"]
            affected = impact(link["id"])
            if cfg["missing"]:
                key, s = "missing:" + link["id"], state("missing:" + link["id"], version)
                first = s.setdefault("first", now)
                age = now - (stamp if stamp is not None else first)
                # Allow the observer to establish a first heartbeat before starting the timer.
                if observer.get("last") is None:
                    s["first"] = now
                fresh = stamp is not None and now - stamp <= 45_000
                level = 1 if age >= cfg["missingSeconds"] * 1000 else 0 if fresh else None
                detail = "Measurements resumed." if fresh else f"No measurements for {cfg['missingSeconds']} seconds."
                transition(key, s, level, title + " · Missing data", detail + affected,
                           suppressed=suppressed or observer.get("last") is None)
            fresh = stamp is not None and now - stamp <= 45_000 and not suppressed
            if cfg["link"]:
                key, s = "link:" + link["id"], state("link:" + link["id"], version)
                level = None
                if fresh and stamp != s.get("sample"):
                    if stamp - s.get("sample", stamp) > 45_000:
                        s.update(bad=0, good=0)
                    s["sample"] = stamp
                    if link.get("referenceId"):
                        result = reading.get("lossAlert")
                        level = {"critical": 2, "warning": 1, "normal": 0}.get(result)
                        # After missing data, require new clean rounds before a recovery.
                        clean = reading.get("packetLoss") == 0
                        s["good"] = s.get("good", 0) + 1 if clean else 0
                        if level == 0 and s["good"] < cfg["recoveryRounds"]:
                            level = None
                    else:
                        failed = reading.get("failureRate") if link["mode"] == "TCP" else reading.get("packetLoss")
                        known = failed is not None or reading.get("latency") is not None
                        bad = known and (reading.get("latency") is None or (failed or 0) > 0)
                        s["bad"] = s.get("bad", 0) + 1 if bad else 0
                        s["good"] = s.get("good", 0) + 1 if known and not bad else 0
                        if s["bad"] >= cfg["failureRounds"]:
                            level = 2
                        elif s["good"] >= cfg["recoveryRounds"]:
                            level = 0
                elif not fresh:
                    s.update(bad=0, good=0)
                if level == 0:
                    detail = f"{cfg['recoveryRounds']} consecutive checks passed."
                elif link.get("referenceId"):
                    loss = reading.get("packetLoss")
                    detail = f"ICMP packet loss · {loss}%" if loss is not None else "No recent ICMP measurement."
                else:
                    detail = f"{cfg['failureRounds']} consecutive {link['mode']} checks reported errors."
                transition(key, s, level, title + " · Link issue", detail + affected, suppressed)
            if cfg["latency"]:
                key, s = "latency:" + link["id"], state("latency:" + link["id"], version)
                level = None
                if fresh and reading.get("latency") is not None and link.get("baseline") is not None:
                    if stamp - s.get("sample", stamp) > 45_000:
                        s.pop("goodSince", None)
                        s.pop("badSince", None)
                    s["sample"] = stamp
                    if link["elevated"]:
                        s.pop("goodSince", None)
                        since = s.setdefault("badSince", now)
                        if now - since >= cfg["latencySeconds"] * 1000:
                            level = 1
                    else:
                        s.pop("badSince", None)
                        since = s.setdefault("goodSince", now)
                        if now - since >= 60_000:
                            level = 0
                else:
                    s.pop("badSince", None)
                    s.pop("goodSince", None)
                detail = (
                    f"Elevated for {cfg['latencySeconds']} seconds." if level
                    else "Latency has been normal for 60 seconds." if level == 0
                    else "Waiting for latency to stabilize."
                )
                if reading.get("latency") is not None and link.get("baseline") is not None:
                    detail = f"Latency {reading['latency']} ms · Baseline {link['baseline']} ms\n" + detail
                transition(key, s, level, title + " · High latency", detail + affected, suppressed)

        if cfg["quota"]:
            for n in nodes.values():
                remaining, quota = n.get("remaining"), n.get("quotaGiB")
                if n.get("unlimited") or not quota:
                    continue
                period = billing_period(now, n.get("resetDay"))
                key = "quota:" + n["id"]
                s = state(key, [period, quota])
                if remaining is None:
                    continue
                percent = 100 * remaining / quota
                level = 3 if percent <= 5 else 2 if percent <= 10 else 1 if percent <= 20 else 0
                highest = s.get("highest", 0)
                if level > highest or (level and s.get("level") and level >= highest):
                    transition(key, s, level, n["name"] + " · Traffic remaining", f"{percent:.1f}% left ({remaining:.1f} of {quota:g} GiB)")
                    s["highest"] = max(highest, level)
                elif not level and s.get("level"):
                    # Refilled balance is not a network recovery; each billing-period threshold fires once.
                    s["level"] = 0

        for key, value in current.items():
            serialized = json.dumps(value, ensure_ascii=False, sort_keys=True)
            if serialized != json.dumps(stored.get(key), ensure_ascii=False, sort_keys=True):
                db.execute("INSERT INTO notification_state VALUES(?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body", (key, serialized))
        for key in stored.keys() - current.keys():
            db.execute("DELETE FROM notification_state WHERE id=?", (key,))
            db.execute("UPDATE notification_jobs SET status='cancelled',error='Rule or task removed' WHERE incident=? AND status='pending'", (key,))
        db.execute("DELETE FROM notification_jobs WHERE created<? AND status NOT IN ('pending','sending')", (now - RETENTION,))

    def message(self, text, now):
        stamp = datetime.fromtimestamp(now / 1000, timezone.utc).strftime("%m-%d %H:%M UTC")
        return text[:3500] + f"\n{stamp}" + ("\n" + self.origin if self.origin else "")


class Dispatcher:
    def __init__(self, state, settings, send=telegram.send):
        self.state, self.settings, self.send = state, settings, send

    def deliver_one(self, db, now=None):
        now = now_ms() if now is None else now
        cfg = self.settings.read()
        with db:
            db.executemany("UPDATE notification_jobs SET status='cancelled',error='Link muted' WHERE incident=? AND status='pending'",
                           [(key,) for key in muted_incidents(cfg)])
            db.execute("UPDATE notification_jobs SET status='cancelled',error='Destination changed' WHERE status='pending' AND destination!=?", (destination(cfg),))
            if not enabled(cfg, now):
                db.execute("""UPDATE notification_state SET body=json_set(body,'$.announced',0)
                              WHERE id IN (SELECT incident FROM notification_jobs WHERE status='pending' AND phase!='test')""")
                db.execute("UPDATE notification_jobs SET status='cancelled',error='Notifications paused or muted' WHERE status='pending' AND phase!='test'")
            row = db.execute("SELECT * FROM notification_jobs WHERE status='pending' AND due<=? ORDER BY id LIMIT 1", (now,)).fetchone()
            if row is None:
                return False
            db.execute("UPDATE notification_jobs SET status='sending',attempts=attempts+1 WHERE id=?", (row["id"],))
        # Never hold the SQLite write lock while connecting to Telegram.
        try:
            message_id = self.send(cfg["token"], cfg["chatId"], row["body"], cfg["topicId"])
        except telegram.DeliveryError as err:
            attempts = row["attempts"] + 1
            retry = err.retry_after is not None and attempts < 6 and now - row["created"] < 3_600_000
            delay = max(err.retry_after or 0, min(900, 15 * 2**(attempts - 1)))
            with db:
                db.execute("UPDATE notification_jobs SET status=?,error=?,due=? WHERE id=?",
                           ("pending" if retry else "failed", str(err), now + delay * 1000, row["id"]))
        else:
            with db:
                db.execute("UPDATE notification_jobs SET status='sent',sent=?,message_id=?,error=NULL WHERE id=?", (now_ms(), message_id, row["id"]))
                db.execute("""UPDATE notification_state SET body=json_set(body,'$.delivered',json('true'))
                              WHERE id=? AND json_extract(body,'$.since')=? AND json_extract(body,'$.destination')=?""",
                           (row["incident"], row["episode"], row["destination"]))
        return True

    def run(self, stopped):
        with closing(connect(self.state)) as db:
            with db:
                db.execute("UPDATE notification_jobs SET status='pending' WHERE status='sending'")
            while not stopped.is_set():
                try:
                    self.deliver_one(db)
                except sqlite3.Error:
                    print("Notification queue unavailable. Retrying shortly.", flush=True)
                stopped.wait(1)
