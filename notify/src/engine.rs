//! Each incident is scoped to a measurement version and an episode. Re-evaluating
//! the same sample or restarting the server must not count as another round.
use crate::{
    destination, enabled, list, muted_incidents, number, queue::Queue, text, Result, Settings, DAY,
};
use chrono::{DateTime, Datelike};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const HEARTBEAT_FRESH: i64 = 15_000;
const LINK_FRESH: i64 = 45_000;

// Also readable by the original implementation, where a missing timer starts
// at the current observation. Never serialize absent timers as explicit nulls.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Incident {
    version: Value,
    since: i64,
    level: i64,
    announced: i64,
    destination: String,
    delivered: bool,
    title: String,
    detail: String,
    suppressed: bool,
    muted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    first: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bad_since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    good_since: Option<i64>,
    bad: i64,
    good: i64,
    highest: i64,
}

fn duration(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, seconds / 60 % 60)
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

pub fn billing_period(now: i64, reset_day: Option<i64>) -> Option<i64> {
    let day = reset_day?;
    let date = DateTime::from_timestamp_millis(now)?.date_naive();
    let before_reset = i64::from(date.day()) < day && date.succ_opt()?.month() == date.month();
    Some(i64::from(date.year()) * 12 + i64::from(date.month()) - i64::from(before_reset))
}

fn impact(snap: &Value, key: &Value, node: bool) -> String {
    let touching: HashSet<_> = list(&snap["links"])
        .iter()
        .filter(|l| node && (&l["from"] == key || &l["to"] == key))
        .map(|l| text(&l["id"]))
        .collect();
    let labels: Vec<_> = list(&snap["routes"])
        .iter()
        .filter(|r| {
            if node {
                &r["entry"] == key || list(&r["tail"]).iter().any(|l| touching.contains(text(l)))
            } else {
                list(r.get("links").unwrap_or(&r["tail"])).contains(key)
            }
        })
        .map(|r| text(&r["name"]))
        .collect();
    if labels.is_empty() {
        String::new()
    } else {
        format!("\nRoutes · {}", labels.join(", "))
    }
}

struct Engine<'a> {
    queue: Queue<'a>,
    origin: Option<&'a str>,
    cfg: Value,
    muted: HashSet<String>,
    stored: HashMap<String, Incident>,
}

impl Settings {
    /// Called in the same transaction that records the dashboard summaries.
    pub fn evaluate(&self, db: &Connection, snap: &Value, origin: Option<&str>) -> Result<()> {
        let cfg = self.read();
        let now = number(&snap["now"]);
        let mut stored = HashMap::new();
        let mut states = db.prepare("SELECT id,body FROM notification_state")?;
        let mut rows = states.query([])?;
        while let Some(row) = rows.next()? {
            stored.insert(
                row.get(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        let mut engine = Engine {
            queue: Queue {
                db,
                dest: destination(&cfg),
                now,
            },
            muted: muted_incidents(&cfg),
            cfg,
            stored,
            origin,
        };
        let nodes: HashMap<_, _> = list(&snap["nodes"])
            .iter()
            .map(|n| (text(&n["id"]), n))
            .collect();
        let mut offline = HashSet::new();
        for node in list(&snap["nodes"]).iter().filter(|n| n["kind"] == "agent") {
            let down = node["last"]
                .as_i64()
                .is_some_and(|stamp| now - stamp >= number(&engine.cfg["offlineSeconds"]) * 1000);
            if down {
                offline.insert(text(&node["id"]));
            }
            if engine.cfg["host"] == true {
                engine.host(node, down, impact(snap, &node["id"], true))?;
            }
        }
        for link in list(&snap["links"]) {
            if text(&link["mode"]).is_empty() || link["needsAddress"] == true {
                continue;
            }
            let reference = link["referenceId"].is_string();
            if !reference
                && link["standalone"] != true
                && !list(&snap["routes"])
                    .iter()
                    .any(|r| list(&r["tail"]).contains(&link["id"]))
            {
                continue;
            }
            let Some(observer) = nodes
                .get(text(&link["observer"]))
                .filter(|n| n["kind"] == "agent")
            else {
                continue;
            };
            let suppressed = engine.cfg["host"] == true && offline.contains(text(&observer["id"]));
            let title = if reference {
                text(&link["name"]).to_owned()
            } else {
                format!(
                    "{} → {}",
                    text(&nodes[text(&link["from"])]["name"]),
                    text(&nodes[text(&link["to"])]["name"])
                )
            };
            let segment = Segment {
                link,
                title,
                affected: impact(snap, &link["id"], false),
                suppressed,
                stamp: link["last"].as_i64(),
            };
            if engine.cfg["missing"] == true {
                engine.missing(&segment, observer["last"].is_null())?;
            }
            if engine.cfg["link"] == true {
                engine.failure(&segment)?;
            }
            if engine.cfg["latency"] == true {
                engine.latency(&segment)?;
            }
        }
        if engine.cfg["quota"] == true {
            for node in list(&snap["nodes"]) {
                engine.quota(node)?;
            }
        }
        for key in engine.stored.keys() {
            db.execute("DELETE FROM notification_state WHERE id=?", [key])?;
            db.execute("UPDATE notification_jobs SET status='cancelled',error='Rule or task removed' WHERE incident=? AND status='pending'", [key])?;
        }
        db.execute(
            "DELETE FROM notification_jobs WHERE created<? AND status NOT IN ('pending','sending')",
            [now - 30 * DAY],
        )?;
        Ok(())
    }
}

struct Segment<'a> {
    link: &'a Value,
    title: String,
    affected: String,
    suppressed: bool,
    stamp: Option<i64>,
}

impl Segment<'_> {
    fn fresh(&self, now: i64) -> Option<i64> {
        self.stamp
            .filter(|t| now - t <= LINK_FRESH && !self.suppressed)
    }
    fn version(&self) -> Value {
        self.link
            .get("version")
            .unwrap_or(&self.link["referenceId"])
            .clone()
    }
    fn key(&self, kind: &str) -> String {
        format!("{kind}:{}", text(&self.link["id"]))
    }
}

impl Engine<'_> {
    fn state(&self, key: &str, version: Value) -> Result<Incident> {
        if let Some(old) = self.stored.get(key) {
            // Quota versions contain [billing period, GiB]. A JSON round trip
            // through the browser may change 100.0 to 100 without a new quota.
            let same_quota = version.is_array()
                && old.version.is_array()
                && old.version[0] == version[0]
                && old.version[1].as_f64() == version[1].as_f64();
            if old.version == version || same_quota {
                return Ok(old.clone());
            }
        }
        self.queue.db.execute(
            "UPDATE notification_jobs SET status='cancelled',error='Measurement settings changed' WHERE incident=? AND status='pending'",
            [key],
        )?;
        Ok(Incident {
            version,
            since: self.queue.now,
            ..Default::default()
        })
    }

    fn save(&mut self, key: &str, state: Incident) -> Result<()> {
        if self.stored.remove(key).as_ref() != Some(&state) {
            self.queue.db.execute(
                "INSERT INTO notification_state VALUES(?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                params![key, serde_json::to_string(&state)?],
            )?;
        }
        Ok(())
    }

    fn message(&self, body: &str) -> String {
        let stamp = DateTime::from_timestamp_millis(self.queue.now).unwrap();
        let mut result = format!(
            "{}\n{}",
            body.chars().take(3500).collect::<String>(),
            stamp.format("%m-%d %H:%M UTC")
        );
        if let Some(origin) = self.origin {
            result.push('\n');
            result.push_str(origin);
        }
        result
    }

    fn transition(
        &mut self,
        key: &str,
        mut s: Incident,
        level: Option<i64>,
        title: String,
        detail: String,
        suppressed: bool,
    ) -> Result<()> {
        let queue = &self.queue;
        let now = queue.now;
        let db = queue.db;
        s.title = title;
        s.detail = detail;
        s.suppressed = suppressed;
        s.muted = self.muted.contains(key);
        let notify = enabled(&self.cfg, now) && !suppressed && !s.muted;
        match level {
            Some(0) if s.level > 0 => {
                let delivered: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM notification_jobs WHERE incident=? AND episode=? AND destination=? AND status IN ('sent','sending'))",
                    params![key, s.since, queue.dest], |row| row.get(0),
                )?;
                db.execute("UPDATE notification_jobs SET status='cancelled',error='Recovered before delivery' WHERE incident=? AND episode=? AND status='pending'",
                    params![key, s.since])?;
                if notify && (delivered || (s.delivered && s.destination == queue.dest)) {
                    let body = format!(
                        "✅ EPICYCLE · Recovered\n{}\nDuration · {}\n{}",
                        s.title,
                        duration(now - s.since),
                        s.detail
                    );
                    queue.enqueue(key, s.since, "recovery", &s.title, &self.message(&body))?;
                }
                s.level = 0;
                s.announced = 0;
                s.since = now;
            }
            Some(value) if value > 0 => {
                if s.level == 0 {
                    s.since = now;
                    s.announced = 0;
                    s.destination.clear();
                    s.delivered = false;
                }
                s.level = s.level.max(value);
            }
            _ => {}
        }

        if suppressed || s.muted {
            let reason = if s.muted {
                "Link muted"
            } else {
                "Included in the probe outage alert"
            };
            let cancelled = db.execute("UPDATE notification_jobs SET status='cancelled',error=? WHERE incident=? AND status='pending'", [reason, key])?;
            if cancelled != 0 || s.muted {
                s.announced = 0;
            }
        } else if s.level > 0 && notify {
            let announced = if s.destination == queue.dest {
                s.announced
            } else {
                0
            };
            if s.level > announced {
                let (phase, label) = if announced > 0 {
                    ("escalation", "Escalation")
                } else {
                    ("alarm", "Alert")
                };
                let symbol = if s.level >= 2 { "🔴" } else { "⚠️" };
                let body = format!("{symbol} EPICYCLE · {label}\n{}\n{}", s.title, s.detail);
                db.execute("UPDATE notification_jobs SET status='cancelled',error='Replaced by a newer alert' WHERE incident=? AND episode=? AND status='pending'",
                    params![key, s.since])?;
                queue.enqueue(key, s.since, phase, &s.title, &self.message(&body))?;
                if s.destination != queue.dest {
                    s.delivered = false;
                }
                s.announced = s.level;
                s.destination.clone_from(&queue.dest);
            }
        }
        self.save(key, s)
    }

    fn host(&mut self, node: &Value, down: bool, affected: String) -> Result<()> {
        let now = self.queue.now;
        let key = format!("host:{}", text(&node["id"]));
        let mut s = self.state(&key, json!(0))?;
        let age = node["last"].as_i64().map(|stamp| now - stamp);
        let level = if age.is_some_and(|d| d <= HEARTBEAT_FRESH) {
            (now - *s.good_since.get_or_insert(now) >= 30_000).then_some(0)
        } else {
            s.good_since = None;
            down.then_some(2)
        };
        let detail = match level {
            Some(2) => format!(
                "No heartbeat for {}. Host status unknown.",
                duration(age.unwrap())
            ),
            Some(0) => "Heartbeats have been stable for 30 seconds.".into(),
            _ => "Waiting for steady heartbeats.".into(),
        };
        let title = format!("{} · Probe unreachable", text(&node["name"]));
        self.transition(&key, s, level, title, detail + &affected, false)
    }

    fn missing(&mut self, seg: &Segment, waiting: bool) -> Result<()> {
        let now = self.queue.now;
        let key = seg.key("missing");
        let mut s = self.state(&key, seg.version())?;
        let first = *s.first.get_or_insert(now);
        let age = now - seg.stamp.unwrap_or(first);
        if waiting {
            s.first = Some(now);
        }
        let seconds = number(&self.cfg["missingSeconds"]);
        let fresh = seg.stamp.is_some_and(|stamp| now - stamp <= LINK_FRESH);
        let level = if age >= seconds * 1000 {
            Some(1)
        } else {
            fresh.then_some(0)
        };
        let detail = if fresh {
            "Measurements resumed.".into()
        } else {
            format!("No measurements for {seconds} seconds.")
        };
        self.transition(
            &key,
            s,
            level,
            format!("{} · Missing data", seg.title),
            detail + &seg.affected,
            seg.suppressed || waiting,
        )
    }

    fn failure(&mut self, seg: &Segment) -> Result<()> {
        let key = seg.key("link");
        let mut s = self.state(&key, seg.version())?;
        let link = seg.link;
        let reading = &link["reading"];
        let reference = link["referenceId"].is_string();
        let failures = number(&self.cfg["failureRounds"]);
        let recovery = number(&self.cfg["recoveryRounds"]);
        let mut level = None;
        match seg.fresh(self.queue.now) {
            Some(stamp) if Some(stamp) != s.sample => {
                if s.sample.is_some_and(|old| stamp - old > LINK_FRESH) {
                    s.bad = 0;
                    s.good = 0;
                }
                s.sample = Some(stamp);
                if reference {
                    s.good = if reading["packetLoss"].as_f64() == Some(0.) {
                        s.good + 1
                    } else {
                        0
                    };
                    level = match text(&reading["lossAlert"]) {
                        "critical" => Some(2),
                        "warning" => Some(1),
                        "normal" if s.good >= recovery => Some(0),
                        _ => None,
                    };
                } else {
                    let failed = reading[if link["mode"] == "TCP" {
                        "failureRate"
                    } else {
                        "packetLoss"
                    }]
                    .as_f64();
                    let known = failed.is_some() || !reading["latency"].is_null();
                    let bad =
                        known && (reading["latency"].is_null() || failed.unwrap_or_default() > 0.);
                    s.bad = if bad { s.bad + 1 } else { 0 };
                    s.good = if known && !bad { s.good + 1 } else { 0 };
                    if s.bad >= failures {
                        level = Some(2);
                    } else if s.good >= recovery {
                        level = Some(0);
                    }
                }
            }
            None => {
                s.good = 0;
                s.bad = 0;
            }
            _ => {}
        }
        let detail = if level == Some(0) {
            format!("{recovery} consecutive checks passed.")
        } else if reference {
            if reading["packetLoss"].is_null() {
                "No recent ICMP measurement.".into()
            } else {
                format!("ICMP packet loss · {}%", reading["packetLoss"])
            }
        } else {
            format!(
                "{failures} consecutive {} checks reported errors.",
                text(&link["mode"])
            )
        };
        self.transition(
            &key,
            s,
            level,
            format!("{} · Link issue", seg.title),
            detail + &seg.affected,
            seg.suppressed,
        )
    }

    fn latency(&mut self, seg: &Segment) -> Result<()> {
        let now = self.queue.now;
        let key = seg.key("latency");
        let mut s = self.state(&key, seg.version())?;
        let latency = &seg.link["reading"]["latency"];
        let baseline = &seg.link["baseline"];
        let measured = !latency.is_null() && !baseline.is_null();
        let threshold = number(&self.cfg["latencySeconds"]);
        let level = if let Some(stamp) = seg.fresh(now).filter(|_| measured) {
            if s.sample.is_some_and(|old| stamp - old > LINK_FRESH) {
                s.bad_since = None;
                s.good_since = None;
            }
            s.sample = Some(stamp);
            if seg.link["elevated"] == true {
                s.good_since = None;
                (now - *s.bad_since.get_or_insert(now) >= threshold * 1000).then_some(1)
            } else {
                s.bad_since = None;
                (now - *s.good_since.get_or_insert(now) >= 60_000).then_some(0)
            }
        } else {
            s.bad_since = None;
            s.good_since = None;
            None
        };
        let mut detail = match level {
            Some(1) => format!("Elevated for {threshold} seconds."),
            Some(0) => "Latency has been normal for 60 seconds.".into(),
            _ => "Waiting for latency to stabilize.".into(),
        };
        if measured {
            detail = format!("Latency {latency} ms · Baseline {baseline} ms\n{detail}");
        }
        self.transition(
            &key,
            s,
            level,
            format!("{} · High latency", seg.title),
            detail + &seg.affected,
            seg.suppressed,
        )
    }

    fn quota(&mut self, node: &Value) -> Result<()> {
        let Some(quota) = node["quotaGiB"]
            .as_f64()
            .filter(|v| *v > 0. && node["unlimited"] != true)
        else {
            return Ok(());
        };
        let period = billing_period(self.queue.now, node["resetDay"].as_i64());
        let key = format!("quota:{}", text(&node["id"]));
        let mut s = self.state(&key, json!([period, node["quotaGiB"]]))?;
        if let Some(remaining) = node["remaining"].as_f64() {
            let pct = 100. * remaining / quota;
            let level = if pct <= 5. {
                3
            } else if pct <= 10. {
                2
            } else if pct <= 20. {
                1
            } else {
                0
            };
            if level > s.highest || (level > 0 && s.level > 0 && level == s.highest) {
                s.highest = level;
                let title = format!("{} · Traffic remaining", text(&node["name"]));
                let detail = format!("{pct:.1}% left ({remaining:.1} of {quota} GiB)");
                return self.transition(&key, s, Some(level), title, detail, false);
            }
            if level == 0 && s.level > 0 {
                // Refilled balances do not produce network recovery messages.
                self.queue.db.execute(
                    "UPDATE notification_jobs SET status='cancelled',error='Recovered before delivery'
                     WHERE incident=? AND episode=? AND status='pending'",
                    params![key, s.since],
                )?;
                s.level = 0;
            }
        }
        self.save(&key, s)
    }
}
