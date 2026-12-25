//! One snapshot drives the public topology, stored route totals and notifications.
mod access;
mod history;
mod layout;
mod timing;

use crate::store::{
    billing_period, config, local_minute, now_ms, write_sample, DAY, FRESH, GIB, PRESENCE_DAYS,
};
use crate::{tasks, Result};
pub use history::{history_request, HistoryCache};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use timing::{elevated_at, median, Baselines, ICMP_LOSS, TCP_TIMEOUT};

const LATENCY_FRESH: i64 = 45_000;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn id(item: &Value) -> &str {
    text(&item["id"])
}
fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
fn by_id(items: &[Value]) -> HashMap<&str, &Value> {
    items.iter().map(|v| (id(v), v)).collect()
}
fn series(item: &Value) -> String {
    tasks::series_id(id(item), item["version"].as_i64().unwrap())
}

// Match the compensated sum used by Python 3.12. Even a last-bit difference
// in two branch centres can break a tie and rearrange a whole column.
#[derive(Default)]
struct Sum {
    value: f64,
    correction: f64,
}

impl Sum {
    fn add(&mut self, v: f64) {
        let total = self.value + v;
        self.correction += if self.value.abs() >= v.abs() {
            (self.value - total) + v
        } else {
            (v - total) + self.value
        };
        self.value = total;
    }

    fn total(&self) -> f64 {
        self.value + self.correction
    }
}

impl std::iter::Sum<f64> for Sum {
    fn sum<I: Iterator<Item = f64>>(values: I) -> Self {
        let mut sum = Self::default();
        for v in values {
            sum.add(v);
        }
        sum
    }
}

fn complete_sum(mut values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let first = values.next()?;
    std::iter::once(first)
        .chain(values)
        .sum::<Option<Sum>>()
        .map(|s| s.total())
}

fn daily_availability(db: &Connection, now: i64) -> Result<HashMap<String, Vec<Option<f64>>>> {
    let minute = local_minute(now);
    let today = minute / 1440;
    let oldest = today - PRESENCE_DAYS + 1;
    let mut received = HashMap::new();
    let mut stmt = db.prepare(
        "SELECT id,day,last,minutes FROM presence WHERE kind='host' AND day BETWEEN ? AND ?",
    )?;
    let mut rows = stmt.query([oldest, today])?;
    while let Some(row) = rows.next()? {
        let (key, day, last, minutes) = (
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        );
        received
            .entry(key)
            .or_insert_with(HashMap::new)
            .insert(day, (last, minutes));
    }
    // Monitoring intervals can overlap by a minute across source changes.
    // Exclude the unfinished minute until its first accepted heartbeat.
    let mut expected = HashMap::new();
    let mut ends = HashMap::new();
    let mut stmt =
        db.prepare("SELECT id,first,stop FROM monitoring WHERE kind='host' ORDER BY id,first")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (key, first, stop) = (
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<i64>>(2)?,
        );
        let last = received
            .get(&key)
            .and_then(|days| days.get(&today))
            .map_or(-1, |x| x.0);
        let start = first.max(oldest * 1440).max(*ends.get(&key).unwrap_or(&0));
        let end = minute.max(last + 1).min(stop.unwrap_or(i64::MAX));
        if start >= end {
            continue;
        }
        ends.insert(key.clone(), end);
        let totals = expected
            .entry(key)
            .or_insert_with(|| vec![0i64; PRESENCE_DAYS as usize]);
        for day in start / 1440..=(end - 1) / 1440 {
            totals[(day - oldest) as usize] += end.min((day + 1) * 1440) - start.max(day * 1440);
        }
    }
    Ok(expected
        .into_iter()
        .map(|(key, totals)| {
            let days = received.get(&key);
            let rates = totals
                .into_iter()
                .enumerate()
                .map(|(i, total)| {
                    let count = days
                        .and_then(|d| d.get(&(oldest + i as i64)))
                        .map_or(0, |x| x.1);
                    (total > 0).then(|| count as f64 / total as f64)
                })
                .collect();
            (key, rates)
        })
        .collect())
}

type Groups<T> = HashMap<String, HashMap<String, T>>;

struct Readings {
    now: i64,
    latest: Groups<(i64, Value)>,
    rates: Groups<Option<f64>>,
    sessions: Vec<access::Session>,
    last_report: Option<i64>,
}

impl Readings {
    fn load(db: &Connection, routes: &[Value], now: i64, fixed: bool, tests: bool) -> Result<Self> {
        let mut latest = Groups::new();
        let mut rates = Groups::new();
        let mut last_report = None;
        // The Python reader stably sorted rows from the (kind,id) index by
        // time. Break timestamp ties by collector ID, not insertion order.
        let mut stmt = db.prepare("SELECT kind,id,at,body FROM latest WHERE kind IN ('host','link','access','reference') OR (kind='route' AND ?) ORDER BY at,id")?;
        let mut rows = stmt.query([tests])?;
        let mut sessions = access::Sessions::default();
        let routes = by_id(routes);
        while let Some(row) = rows.next()? {
            let (kind, key, at, body) = (
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Value>(3)?,
            );
            if kind != "reference" {
                last_report = Some(at);
            }
            if kind == "access" {
                if now - at <= FRESH {
                    sessions.add(&key, at, &body, &routes);
                }
            } else {
                latest.entry(kind).or_default().insert(key, (at, body));
            }
        }
        let mut stmt = db.prepare(&format!(
            "SELECT kind,id,avg(CASE WHEN kind='reference' THEN {ICMP_LOSS} ELSE {TCP_TIMEOUT} END)
            FROM samples WHERE (kind IN ('link','reference') OR (kind='peer' AND ?))
            AND at>? AND at<=? GROUP BY kind,id"
        ))?;
        let mut rows = stmt.query(params![!fixed, now - 60_000, now + 2000])?;
        while let Some(row) = rows.next()? {
            rates
                .entry(row.get(0)?)
                .or_default()
                .insert(row.get(1)?, row.get(2)?);
        }
        Ok(Self {
            latest,
            rates,
            now,
            last_report,
            sessions: sessions.items,
        })
    }

    fn get(&self, kind: &str, key: &str) -> (Option<i64>, &Value) {
        self.latest
            .get(kind)
            .and_then(|group| group.get(key))
            .map_or((None, &Value::Null), |(at, body)| (Some(*at), body))
    }

    fn rate(&self, kind: &str, key: &str) -> Option<f64> {
        self.rates.get(kind)?.get(key).copied().flatten()
    }

    fn hosts(&self, db: &Connection, nodes: &mut [Value], routes: &[Value]) -> Result<()> {
        let mut availability = daily_availability(db, self.now)?;
        let mut stmt = db.prepare(
            "SELECT id,used,period,billing.rx,billing.tx FROM meter LEFT JOIN billing USING(id)",
        )?;
        let mut rows = stmt.query([])?;
        let mut meters = HashMap::new();
        while let Some(row) = rows.next()? {
            meters.insert(
                row.get::<_, String>(0)?,
                (
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ),
            );
        }
        let entries: HashSet<_> = routes.iter().map(|r| text(&r["entry"])).collect();
        for n in nodes {
            let (at, host) = self.get("host", id(n));
            let (used, period, rx, tx) = meters.remove(id(n)).unwrap_or_default();
            let used = used.map(|bytes| bytes / GIB);
            n["routed"] = json!(entries.contains(id(n)));
            n["last"] = json!(at);
            n["usedGiB"] = json!(used);
            n["remaining"] = json!(used
                .zip(n["quotaGiB"].as_f64())
                .map(|(used, quota)| (quota - used).max(0.0)));
            if n["kind"] == "agent" {
                let days = availability
                    .remove(id(n))
                    .unwrap_or_else(|| vec![None; PRESENCE_DAYS as usize]);
                n["availability"] = json!(days);
                let current = period == billing_period(self.now, n["resetDay"].as_i64());
                n["billingDownBytes"] = json!(rx.filter(|_| current));
                n["billingUpBytes"] = json!(tx.filter(|_| current));
                let status = match at {
                    None => "waiting",
                    Some(t) if self.now - t <= FRESH => "online",
                    _ => "offline",
                };
                n["state"] = json!(status);
                n["host"] = if at.is_some() {
                    host.clone()
                } else {
                    json!({})
                };
                n["reading"] = if status == "online" {
                    host.clone()
                } else {
                    json!({})
                };
            } else {
                n["state"] = n["kind"].clone();
            }
        }
        Ok(())
    }

    fn segments(&self, nodes: &[Value], links: &mut [Value], routes: &[Value]) {
        let nodes = by_id(nodes);
        let tails: HashSet<_> = routes
            .iter()
            .flat_map(|r| list(&r["tail"]).iter().map(text))
            .collect();
        for l in links {
            let stored = series(l);
            let (at, sample) = self.get("link", &stored);
            let target = nodes[text(if l["observer"] == l["to"] {
                &l["from"]
            } else {
                &l["to"]
            })];
            let observer = nodes.get(text(&l["observer"]));
            l["pending"] = json!(
                !l["mode"].is_null()
                    && at.is_none()
                    && (l["standalone"] == true || tails.contains(id(l)))
            );
            l["needsAddress"] = json!(
                !l["mode"].is_null()
                    && observer.is_some_and(|n| n["source"] == "system")
                    && (text(&target["address"]).is_empty()
                        || (l["mode"] == "TCP" && target["port"].is_null()))
            );
            l["last"] = json!(at);
            l["reading"] = if at.is_some_and(|t| self.now - t <= LATENCY_FRESH) {
                sample.clone()
            } else {
                json!({})
            };
            if l["mode"] == "TCP" && l["reading"].as_object().is_some_and(|o| !o.is_empty()) {
                l["reading"]["tcpLoss"] = json!(self.rate("link", &stored));
            }
        }
    }
}

fn quality(db: &Connection, links: &mut [Value], now: i64) -> Result<()> {
    let mut baselines = Baselines::new(db, now, Some(3));
    for l in links {
        let s = &l["reading"];
        let latency = s["latency"].as_f64();
        let failures = s["failureRate"].as_f64();
        let loss = s[if l["mode"] == "TCP" {
            "tcpLoss"
        } else {
            "packetLoss"
        }]
        .as_f64();
        let rates = !s["forward"].is_null() || !s["reverse"].is_null();
        let reference = l["referenceId"].is_string();
        let fault = if reference {
            matches!(text(&s["lossAlert"]), "warning" | "critical")
        } else {
            latency.is_none() || loss.unwrap_or(0.) > 0. || failures.unwrap_or(0.) > 0.
        };
        // Never expose the source address in a viewer's link.
        let peer = l.as_object_mut().unwrap().remove("_peer");
        let baseline = if latency.is_none() {
            None
        } else if let Some(raw) = peer {
            baselines.get("peer", text(&raw), "$.latency")?
        } else if reference {
            baselines.get("reference", text(&l["referenceId"]), "$.latency")?
        } else {
            baselines.get("link", &series(l), "$.latency")?
        };
        let elevated = latency
            .zip(elevated_at(baseline))
            .is_some_and(|(v, threshold)| v >= threshold);
        let measured = latency.is_some() || failures.is_some() || loss.is_some();
        l["rates"] = json!(rates);
        l["baseline"] = json!(baseline);
        l["elevated"] = json!(elevated);
        l["measured"] = json!(measured);
        l["state"] = json!(if measured && (fault || elevated) {
            "degraded"
        } else if measured {
            "normal"
        } else if l["pending"] == true {
            "pending"
        } else {
            "unmeasured"
        });
    }
    Ok(())
}

fn overview(nodes: &[Value], links: &[Value]) -> Value {
    let hosts: Vec<_> = nodes.iter().filter(|n| n["kind"] == "agent").collect();
    let online: Vec<_> = hosts.iter().filter(|n| n["state"] == "online").collect();
    let mut delays: Vec<_> = links
        .iter()
        .filter_map(|l| l["reading"]["latency"].as_f64())
        .collect();
    delays.sort_unstable_by(f64::total_cmp);
    let faults = links
        .iter()
        .any(|l| l["measured"] == true)
        .then(|| links.iter().filter(|l| l["state"] == "degraded").count());
    json!({"online":online.len(),"total":hosts.len(),"delay":median(&delays),"faults":faults,
        "upload":complete_sum(online.iter().map(|n|n["reading"]["up"].as_f64())),
        "download":complete_sum(online.iter().map(|n|n["reading"]["down"].as_f64()))})
}

fn route_summary(
    readings: &Readings,
    route: &mut Value,
    entry: &Value,
    access: &[Value],
    links: &HashMap<&str, &Value>,
    success: Option<f64>,
) -> Value {
    let rid = id(route).to_owned();
    let tail = list(&route["tail"]);
    let mut paths: Vec<Vec<&Value>> = access
        .iter()
        .filter(|l| {
            l["traffic"].get(&rid).is_some() || list(&l["candidates"]).contains(&route["id"])
        })
        .map(|l| std::iter::once(&l["id"]).chain(tail).collect())
        .collect();
    if paths.is_empty() && !tail.is_empty() {
        paths.push(tail.iter().collect());
    }
    let mut seen = HashSet::new();
    let unique: Vec<_> = paths
        .iter()
        .flatten()
        .map(|v| text(v))
        .filter(|&k| seen.insert(k))
        .collect();
    let legs: Vec<_> = unique
        .iter()
        .map(|k| links[k])
        .filter(|l| l["referenceId"].is_null())
        .collect();
    let measured = legs.iter().filter(|l| l["measured"] == true).count();
    let faults = (measured > 0).then(|| legs.iter().filter(|l| l["state"] == "degraded").count());
    let (at, attempt) = readings.get("route", &series(route));
    let fresh = at.is_some_and(|t| readings.now - t <= LATENCY_FRESH);
    let status = if fresh {
        attempt["status"].clone()
    } else if at.is_none() && route["test"] == true {
        json!("pending")
    } else {
        Value::Null
    };
    let delays = tail
        .iter()
        .map(|k| links[text(k)]["reading"]["latency"].as_f64());
    let mut estimates = json!({});
    for r in list(&entry["references"]) {
        estimates[id(r)] = json!(complete_sum(
            std::iter::once(r["latency"].as_f64()).chain(delays.clone())
        ));
    }
    let tcp = complete_sum(tail.iter().map(|k| {
        let l = links[text(k)];
        if l["mode"] == "TCP" {
            l["reading"]["latency"].as_f64()
        } else {
            None
        }
    }));
    let upload = complete_sum(
        readings
            .sessions
            .iter()
            .filter_map(|s| s.traffic.get(&rid))
            .map(|t| t["forward"].as_f64()),
    );
    let result = json!({"version":route["version"],"delay":fresh.then_some(&attempt["latency"]),"status":status,
        "source":fresh.then_some(&attempt["source"]),"success":success,"segmentSum":complete_sum(delays),
        "estimates":estimates,"upload":upload,"faults":faults,"measured":measured,"segments":legs.len(),"tcpSum":tcp});
    let paths = json!(paths);
    let unique = json!(unique);
    route["paths"] = paths;
    route["links"] = unique;
    result
}

fn events(
    db: &Connection,
    now: i64,
    nodes: &HashMap<&str, &Value>,
    links: &HashMap<&str, &Value>,
) -> Result<Vec<Value>> {
    let mut stmt = db
        .prepare("SELECT at,kind,id,text,tone FROM events WHERE at>? ORDER BY at DESC LIMIT 100")?;
    let mut rows = stmt.query([now - 3_600_000])?;
    let mut events = Vec::new();
    while let Some(r) = rows.next()? {
        let (at, kind, key, message, tone) = (
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        );
        let (kind, title) = match kind.as_str() {
            "link" if links.contains_key(key.as_str()) => {
                let l = links[key.as_str()];
                let name = |field: &str| text(&nodes[text(&l[field])]["name"]);
                ("link", format!("{} → {}", name("from"), name("to")))
            }
            "host" if nodes.contains_key(key.as_str()) => {
                ("node", text(&nodes[key.as_str()]["name"]).to_owned())
            }
            _ => continue,
        };
        let icon = match tone.as_str() {
            "amber" => "alert",
            "mint" => "check",
            _ => "offline",
        };
        events.push(json!({"type":kind,"id":key,"at":at,"title":title,"text":message,"tone":tone,"icon":icon}));
    }
    Ok(events)
}

fn snapshot(db: &Connection, now: i64, viewer_key: Option<&[u8]>) -> Result<Value> {
    let (revision, mut cfg) = config(db)?;
    let mut nodes = std::mem::take(cfg["nodes"].as_array_mut().unwrap());
    let mut links = std::mem::take(cfg["links"].as_array_mut().unwrap());
    let mut routes = std::mem::take(cfg["routes"].as_array_mut().unwrap());
    let tests = tasks::route_tests_enabled();
    let carriers = tasks::fixed_ingresses();
    let fixed = carriers.as_object().is_some_and(|c| !c.is_empty());
    let readings = Readings::load(db, &routes, now, fixed, tests)?;
    readings.hosts(db, &mut nodes, &routes)?;
    readings.segments(&nodes, &mut links, &routes);
    let (mut sources, mut prefixes) = if fixed {
        access::fixed(db, &carriers, &mut nodes, &routes, &readings)?
    } else {
        let entries: Vec<_> = readings
            .sessions
            .iter()
            .map(|s| text(&s.sample["entry"]))
            .collect();
        let lanes = layout::layout(&mut nodes, &mut links, &entries);
        access::reported(&readings, &routes, &nodes, viewer_key, lanes)
    };
    let access_count = prefixes.len();
    sources.append(&mut nodes);
    prefixes.append(&mut links);
    let (mut nodes, mut links) = (sources, prefixes);
    if fixed {
        layout::layout(&mut nodes, &mut links, &[]);
    }
    layout::ports(&nodes, &mut links);
    quality(db, &mut links, now)?;
    let mut summaries = json!({"all":overview(&nodes,&links)});
    let mut successes = HashMap::new();
    if tests {
        let mut stmt = db.prepare("SELECT id,100.0*sum(json_extract(body,'$.status')='ok')/count(*) FROM samples WHERE kind='route' AND at>? AND at<=? GROUP BY id")?;
        let mut rows = stmt.query([now - 300_000, now + 2000])?;
        while let Some(row) = rows.next()? {
            successes.insert(row.get::<_, String>(0)?, row.get::<_, f64>(1)?);
        }
    }
    let node_map = by_id(&nodes);
    let link_map = by_id(&links);
    for r in &mut routes {
        r["test"] = json!(tests && r["test"] == true);
        let entry = node_map[text(&r["entry"])];
        let success = successes.remove(&series(r));
        summaries[id(r)] = route_summary(
            &readings,
            r,
            entry,
            &links[..access_count],
            &link_map,
            success,
        );
        r["testReady"] = json!(
            r["test"] == true
                && !text(&r["testProxy"]).is_empty()
                && !text(&r["testUrl"]).is_empty()
        );
        if viewer_key.is_some() {
            let fields = r.as_object_mut().unwrap();
            fields.remove("testProxy");
            fields.remove("testUrl");
        }
    }
    let events = events(db, now, &node_map, &link_map)?;
    if viewer_key.is_some() {
        for node in &mut nodes {
            let fields = node.as_object_mut().unwrap();
            fields.remove("address");
            fields.remove("port");
        }
    }
    let mut frame = json!({"now":now,"revision":revision,"lastReport":readings.last_report});
    frame["nodes"] = Value::Array(nodes);
    frame["links"] = Value::Array(links);
    frame["routes"] = Value::Array(routes);
    frame["events"] = Value::Array(events);
    frame["summaries"] = summaries;
    Ok(frame)
}

pub fn state(db: &Connection, viewer_key: Option<&[u8]>, trend: Option<&str>) -> Result<Value> {
    let now = now_ms();
    let mut snap = snapshot(db, now, viewer_key)?;
    let summaries = snap["summaries"].as_object().unwrap();
    let scope =
        trend
            .filter(|k| !k.is_empty())
            .map(|k| if summaries.contains_key(k) { k } else { "all" });
    let mut trends = json!({});
    for (key, value) in summaries {
        if scope.is_some_and(|s| s != key) {
            continue;
        }
        trends[key] = history::trend(db, key, now, value["version"].as_i64())?;
    }
    snap["trends"] = trends;
    Ok(snap)
}

/// The caller holds an immediate transaction across rollup and notification evaluation.
pub fn record_summaries(
    db: &Connection,
    last_states: &mut HashMap<String, String>,
) -> Result<Value> {
    let now = now_ms();
    let snap = snapshot(db, now, None)?;
    for (key, value) in snap["summaries"].as_object().unwrap() {
        let (stored, mut fields) = if let Some(version) = value["version"].as_i64() {
            (
                tasks::series_id(key, version),
                vec!["segmentSum", "upload", "estimates"],
            )
        } else {
            (key.clone(), vec!["upload", "download"])
        };
        if key != "all" && tasks::route_tests_enabled() {
            fields.push("delay");
        }
        let sample = fields
            .into_iter()
            .map(|f| (f.to_owned(), value[f].clone()))
            .collect();
        write_sample(db, "summary", &stored, now, &Value::Object(sample))?;
    }
    for n in list(&snap["nodes"]).iter().filter(|n| n["kind"] == "agent") {
        let (key, status) = (id(n), text(&n["state"]));
        if last_states.get(key).is_some_and(|old| old != status)
            && matches!(status, "online" | "offline")
        {
            let (message, tone) = if status == "online" {
                ("Heartbeat restored", "mint")
            } else {
                ("Heartbeat lost", "neutral")
            };
            db.execute(
                "INSERT INTO events VALUES(?,'host',?,?,?)",
                params![now, key, message, tone],
            )?;
        }
        last_states.insert(key.to_owned(), status.to_owned());
    }
    let oldest = local_minute(now) / 1440 - PRESENCE_DAYS + 1;
    let cutoff = now - DAY - 300_000;
    db.execute("DELETE FROM task_history WHERE closed<?", [cutoff])?;
    db.execute("DELETE FROM presence WHERE day<?", [oldest])?;
    db.execute("DELETE FROM monitoring WHERE stop<=?", [oldest * 1440])?;
    db.execute(
        "DELETE FROM latest WHERE kind IN ('peer','access','ingress','reference') AND at<?",
        [now - DAY],
    )?;
    db.execute(
        "DELETE FROM samples WHERE kind IN ('peer','access') AND at<?",
        [now - DAY],
    )?;
    db.execute("DELETE FROM samples WHERE kind IN ('host','host:system','host:simulated','summary','route','ingress') AND at<?",[cutoff])?;
    db.execute("DELETE FROM samples WHERE at<?", [now - 7 * DAY])?;
    db.execute("DELETE FROM web_sessions WHERE expires<=?", [now])?;
    db.execute("DELETE FROM events WHERE at<?", [cutoff])?;
    Ok(snap)
}

#[cfg(test)]
mod tests;
