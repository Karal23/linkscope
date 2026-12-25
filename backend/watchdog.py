"""Independent panel monitor. No listener, panel credentials, or remote control API."""

import argparse
import json
import os
import signal
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path
from urllib.parse import urlsplit

import telegram


def inspect_panel(origin):
    try:
        request = urllib.request.Request(origin + "/api/v1/health", headers={"Accept": "application/json", "User-Agent": "Linkscope-Watchdog/1"})
        with urllib.request.urlopen(request, timeout=10) as response:
            raw = response.read(4097)
        data = json.loads(raw) if len(raw) <= 4096 else {}
        if not isinstance(data, dict):
            return "Invalid dashboard response"
        stamp = data.get("lastReport")
        now = time.time_ns() // 1_000_000
        if type(data.get("agents")) is not int or data["agents"] < 0 or type(data.get("now")) is not int:
            return "Invalid dashboard response"
        if abs(now - data["now"]) > 120_000:
            return "The dashboard timestamp is out of sync"
        if data["agents"]:
            if type(stamp) is not int or abs(now - stamp) > 120_000:
                return "No new probe data for over two minutes"
        return None
    except (OSError, ValueError, urllib.error.URLError):
        return "Cannot reach the dashboard or read probe data"


class Monitor:
    def __init__(self, config, path, send=telegram.send):
        self.config, self.path, self.send = config, path, send
        self.state = json.loads(path.read_text()) if path.exists() else {}

    def persist(self):
        temporary = self.path.with_suffix(".tmp")
        with temporary.open("w") as file:
            os.fchmod(file.fileno(), 0o600)
            json.dump(self.state, file)
            file.flush()
            os.fsync(file.fileno())
        temporary.replace(self.path)

    def tick(self, problem, now):
        s, cfg = self.state, self.config
        # Confirmation must use continuous observations, including after a process restart.
        if now - s.get("checked", now) > 45:
            s.pop("badSince", None)
            s.pop("goodSince", None)
        s["checked"] = now
        if problem:
            s.pop("goodSince", None)
            since = s.setdefault("badSince", now)
            if now - since >= 60:
                s.setdefault("opened", since)
                s["problem"] = problem
        else:
            s.pop("badSince", None)
            since = s.setdefault("goodSince", now)
            if now - since >= 30 and s.get("opened") is not None:
                s["recovered"] = now
        phase = None
        if s.get("opened") is not None:
            if problem:
                s.pop("recovered", None)
                if not s.get("announced"):
                    phase = "alarm"
            elif s.get("recovered") is not None:
                if s.get("announced"):
                    phase = "recovery"
                else:
                    self.state = {"checked": now}
                    s = self.state
        if phase and now >= s.get("retryAt", 0):
            content = ("⚠️ EPICYCLE · External check failed\n" + s["problem"] if phase == "alarm" else
                       f"✅ EPICYCLE · Dashboard recovered\nChecks have passed for 30 seconds.\nOutage duration · ~{max(1, int((now - s['opened']) / 60))} min")
            try:
                self.send(cfg["token"], cfg["chatId"], content + "\n" + cfg["origin"], cfg.get("topicId"))
            except telegram.DeliveryError as error:
                s["retryAt"] = now + max(60, error.retry_after or 300)
                s["deliveryError"] = str(error)
                print("Watchdog alert failed. " + str(error), flush=True)
            else:
                if phase == "alarm":
                    s["announced"] = True
                    s.pop("deliveryError", None)
                else:
                    self.state = {"checked": now}
                print("Watchdog alert delivered · " + phase, flush=True)
        self.persist()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--test", action="store_true", help="Send one test notification and exit")
    args = parser.parse_args()
    cfg = json.loads(args.config.read_text())
    origin = urlsplit(cfg["origin"])
    if origin.scheme != "https" or not origin.netloc or origin.username or origin.password or origin.path not in ("", "/") or origin.query or origin.fragment:
        parser.error("Use an HTTPS dashboard origin")
    cfg["origin"] = cfg["origin"].rstrip("/")
    if not telegram.valid_token(cfg.get("token")) or not cfg.get("chatId"):
        parser.error("Valid bot settings required")
    if args.test:
        telegram.send(cfg["token"], cfg["chatId"], "EPICYCLE · Watchdog test\nWatchdog notifications are working.\n" + cfg["origin"], cfg.get("topicId"))
        print("Watchdog test delivered")
        return
    args.state.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    monitor = Monitor(cfg, args.state)
    stopped = threading.Event()
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda *_: stopped.set())
    while not stopped.is_set():
        monitor.tick(inspect_panel(cfg["origin"]), time.time())
        stopped.wait(15)


if __name__ == "__main__":
    main()
