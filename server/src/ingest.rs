// All validation, sample writes, meter updates and the receipt share one
// transaction. Late results may extend archives without advancing a receipt.
use crate::{
    accounts, check,
    store::{canonical, config, historical, meter_update, now_ms, peer_id, write_sample},
    tasks::{self, id, Graph},
    validate::{choice, ip_text, items, number, obj, or_word, word},
    Error, Result,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};

const ORDER: &str = "The timestamp must be later than the last report";

fn metrics(raw: &Value, fields: &[&str], percent: &[&str]) -> Result<Value> {
    obj(raw, "sample")?;
    let mut output = json!({});
    for &k in fields {
        if !raw[k].is_null() {
            number(&raw[k], k, if percent.contains(&k) { 100. } else { 1e18 })?;
        }
        output[k] = raw[k].clone();
    }
    Ok(output)
}

fn host_sample(raw: &Value) -> Result<Value> {
    let mut sample = metrics(
        raw,
        &[
            "cpu",
            "ram",
            "disk",
            "up",
            "down",
            "ramUsed",
            "diskUsed",
            "memoryGiB",
            "diskGiB",
        ],
        &["cpu", "ram", "disk"],
    )?;
    for key in [
        "os",
        "kernel",
        "processor",
        "arch",
        "virt",
        "nic",
        "version",
    ] {
        sample[key] = if raw[key].is_null() {
            Value::Null
        } else {
            json!(word(&raw[key], key, 120)?)
        };
    }
    for key in ["boot", "cores", "txBytes", "rxBytes", "procs", "tcp", "udp"] {
        check(
            raw[key].is_null() || raw[key].as_i64().is_some_and(|i| i >= 0),
            400,
            format!("Invalid {key}"),
        )?;
        sample[key] = raw[key].clone();
    }
    Ok(sample)
}

fn link_sample(raw: &Value, mode: &Value) -> Result<Value> {
    let mut s = metrics(
        raw,
        &["latency", "packetLoss", "failureRate", "forward", "reverse"],
        &["packetLoss", "failureRate"],
    )?;
    check(
        mode == "TCP" || s["failureRate"].is_null(),
        400,
        "Connection failure rate requires TCP",
    )?;
    check(
        mode == "ICMP" || s["packetLoss"].is_null(),
        400,
        "Packet loss requires ICMP",
    )?;
    if !raw["tcpTimeout"].is_null() {
        check(
            mode == "TCP" && matches!(raw["tcpTimeout"].as_f64(), Some(0.0 | 100.0)),
            400,
            "Invalid TCP timeout result",
        )?;
        s["tcpTimeout"] = raw["tcpTimeout"].clone();
    }
    check(
        !mode.is_null() || s["latency"].is_null(),
        400,
        "Latency testing is off for this segment",
    )?;
    Ok(s)
}

fn sessions_sample(raw: &Value, routes: &HashMap<&str, &Value>) -> Result<Vec<Value>> {
    let mut sessions = vec![];
    let mut seen = HashSet::new();
    for s in items(raw, "client session", 256)? {
        obj(s, "client")?;
        let ip = s["ip"]
            .as_str()
            .and_then(|s| s.parse::<IpAddr>().ok())
            .ok_or_else(|| Error::bad("Invalid source IP address"))?;
        let entry = word(&s["entry"], "entry node", 120)?;
        check(seen.insert((ip, entry)), 400, "Duplicate client session")?;
        let mode = &s["mode"];
        check(
            mode.is_null() || mode == "TCP" || mode == "ICMP",
            400,
            "Invalid access measurement method option",
        )?;
        let mut traffic = json!({});
        for (rid, rates) in obj(&s["traffic"], "traffic by route")? {
            check(
                routes
                    .get(rid.as_str())
                    .is_some_and(|r| r["entry"] == entry),
                400,
                "The session does not match the route entry",
            )?;
            traffic[rid] = if rates.is_null() {
                Value::Null
            } else {
                metrics(rates, &["forward", "reverse"], &[])?
            };
        }
        check(traffic != json!({}), 400, "The session needs a route")?;
        let mut session = link_sample(s, mode)?;
        session["ip"] = json!(ip_text(ip));
        session["entry"] = json!(entry);
        session["place"] = json!(or_word(&s["place"], "Unknown location", "region", 120)?);
        session["provider"] = json!(or_word(
            &s["provider"],
            "Unknown provider",
            "provider",
            120
        )?);
        session["mode"] = mode.clone();
        session["traffic"] = traffic;
        sessions.push(session);
    }
    Ok(sessions)
}

fn references(db: &Connection, reporter: &str, at: i64, readings: &Value) -> Result<()> {
    let readings = obj(readings, "regional measurement")?;
    check(
        (1..=12).contains(&readings.len()),
        400,
        "Invalid number of regional reference points",
    )?;
    let fixed = tasks::fixed_ingresses();
    for (key, raw) in readings {
        check(
            (1..=32).contains(&key.len())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            400,
            "Invalid regional reference ID",
        )?;
        obj(raw, "regional reference")?;
        let mode = choice(
            raw,
            "mode",
            "TCP",
            &["TCP", "ICMP"],
            "regional measurement method",
        )?;
        let (mut region, mut provider) = (&raw["region"], &raw["provider"]);
        if fixed.get("zj-ct").is_some() {
            let target = &fixed[key];
            if region == "浙江"
                && matches!(
                    (key.as_str(), provider.as_str()),
                    ("zj-ct", Some("电信")) | ("zj-cu", Some("联通"))
                )
            {
                (region, provider) = (&target["region"], &target["provider"]);
            }
            check(
                target["mode"] == mode
                    && target["region"] == *region
                    && target["provider"] == *provider,
                409,
                "This regional reference was not assigned to this probe",
            )?;
        }
        let mut reading = link_sample(raw, &json!(mode))?;
        reading["mode"] = json!(mode);
        reading["region"] = json!(word(region, "reference region", 30)?);
        reading["provider"] = json!(word(provider, "reference provider", 40)?);
        let suffix = if mode == "ICMP" { "-icmp" } else { "" };
        write_sample(
            db,
            "reference",
            &format!("{reporter}/{key}{suffix}"),
            at,
            &reading,
        )?;
    }
    Ok(())
}

fn result_task(
    db: &Connection,
    graph: &Graph,
    kind: &str,
    key: &str,
    raw: &Value,
    reporter: &str,
    source: &str,
) -> Result<(Value, bool)> {
    check(
        kind != "route" || tasks::route_tests_enabled(),
        409,
        "Route testing is disabled. Fetch the latest tasks.",
    )?;
    obj(raw, "measurement result")?;
    let version = raw["version"]
        .as_i64()
        .filter(|i| *i > 0)
        .ok_or_else(|| Error::new(409, "Missing measurement version. Fetch the latest tasks."))?;
    let item = graph
        .item(kind, key)
        .filter(|item| item["version"] == version);
    let task = if let Some(item) = item {
        graph.definition(kind, item)
    } else {
        db.query_row(
            "SELECT body FROM task_history WHERE kind=? AND id=? AND version=?",
            params![kind, key, version],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::new(409, "Unknown measurement version. Fetch the latest tasks."))?
    };
    check(
        task["observer"] == reporter && task["source"] == source,
        403,
        "This probe is not authorized for this measurement",
    )?;
    check(
        raw["observer"] == reporter && raw["target"] == task["target"],
        409,
        "Measurement direction does not match the assigned task",
    )?;
    check(
        task.get("enabled").is_none_or(|v| v == true),
        400,
        "End-to-end testing is off for this route",
    )?;
    Ok((task, item.is_some()))
}

fn link_event(
    db: &Connection,
    key: &str,
    stored: &str,
    at: i64,
    s: &Value,
    mode: &Value,
) -> Result<()> {
    let fault = |v: &Value| {
        ["packetLoss", "failureRate"]
            .iter()
            .any(|k| v[*k].as_f64().unwrap_or_default() > 0.)
    };
    let old: Value = db
        .query_row(
            "SELECT body FROM latest WHERE kind='link' AND id=?",
            [stored],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    if fault(s) != fault(&old) {
        let (text, tone) = if !fault(s) {
            ("Link quality recovered", "mint")
        } else if mode == "ICMP" {
            ("Packet loss detected", "amber")
        } else {
            ("Connection failure detected", "amber")
        };
        db.execute(
            "INSERT INTO events VALUES(?,'link',?,?,?)",
            params![at, key, text, tone],
        )?;
    }
    Ok(())
}

pub fn ingest(db: &Connection, report: &Value, reporter: &str, source: &str) -> Result<()> {
    let (_, cfg) = config(db)?;
    let graph = Graph::new(&cfg);
    let scope = accounts::authorize(db, &graph, reporter, source)?;
    let has = |key: &str| report.get(key).is_some();
    if scope.is_some() {
        check(
            has("sessions") && !has("host") && !has("links") && !has("routes"),
            403,
            "Access collectors can only report their own sessions",
        )?;
    }
    let client = reporter == "client";
    let receipt = if client && source == "simulated" {
        "client@simulated"
    } else {
        reporter
    };
    let now = now_ms();
    let at = report["at"]
        .as_i64()
        .filter(|n| (now - 300_000..=now + 2000).contains(n))
        .ok_or_else(|| {
            Error::bad("Use a Unix timestamp in milliseconds from the last five minutes")
        })?;
    let digest = hex::encode(Sha256::digest(canonical(report)));
    let prior = db
        .query_row(
            "SELECT at,digest FROM receipts WHERE id=?",
            [receipt],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if prior
        .as_ref()
        .is_some_and(|(t, d)| *t == at && *d == digest)
    {
        return Ok(());
    }
    let ordered = prior.is_none_or(|(t, _)| at > t);
    let mut current = has("host");
    check(!current || ordered, 409, ORDER)?;
    check(
        ["host", "links", "routes", "sessions", "references"]
            .into_iter()
            .any(has),
        400,
        "No samples to save",
    )?;
    if has("references") {
        check(
            scope.is_none()
                && !client
                && source == "system"
                && graph.routes.values().any(|r| r["entry"] == reporter),
            403,
            "Only a probe at the route entry can report regional measurements",
        )?;
        check(ordered, 409, ORDER)?;
        current = true;
        references(db, reporter, at, &report["references"])?;
    }
    if has("host") {
        check(!client, 403, "Test clients cannot report host metrics")?;
        let h = host_sample(&report["host"])?;
        meter_update(db, graph.nodes[reporter], &h, at)?;
        write_sample(db, "host", reporter, at, &h)?;
    }
    for (group, kind, label) in [("links", "link", "segment"), ("routes", "route", "route")] {
        if kind == "route" && (has("routes") || has("sessions")) {
            check(
                client || scope.is_some(),
                403,
                "Only clients can report routes and sessions",
            )?;
        }
        let Some(raws) = report.get(group) else {
            continue;
        };
        for (key, raw) in obj(raws, label)? {
            let (task, active) = result_task(db, &graph, kind, key, raw, reporter, source)?;
            let mut s = if kind == "link" {
                link_sample(raw, &task["mode"])?
            } else {
                let status = choice(
                    raw,
                    "status",
                    "",
                    &["ok", "timeout", "failed"],
                    "request status",
                )?;
                if status == "ok" {
                    number(&raw["latency"], "end-to-end latency", 1e15)?;
                }
                json!({"status":status,"latency":(status=="ok").then_some(&raw["latency"]),"source":source})
            };
            for k in ["version", "observer", "target"] {
                s[k] = task[k].clone();
            }
            let stored = tasks::series_id(key, task["version"].as_i64().unwrap());
            if !active {
                historical(db, kind, &stored, at, &s)?;
                continue;
            }
            check(ordered, 409, ORDER)?;
            current = true;
            if kind == "link" {
                link_event(db, key, &stored, at, &s, &task["mode"])?;
            }
            write_sample(db, kind, &stored, at, &s)?;
        }
    }
    if has("sessions") {
        let routes: HashMap<_, _> = graph
            .routes
            .values()
            .copied()
            .filter(|r| {
                r["testSource"] == source
                    && scope.as_ref().is_none_or(|allowed| allowed.contains(id(r)))
            })
            .map(|r| (id(r), r))
            .collect();
        let versions = obj(&report["routeVersions"], "session route version")?;
        check(
            versions.values().all(|v| v.as_i64().is_some_and(|i| i > 0)),
            400,
            "Invalid route version for this session",
        )?;
        // A stale snapshot, even an empty one, must not clear newer sessions.
        if versions.len() == routes.len()
            && routes
                .iter()
                .all(|(k, r)| versions.get(*k) == Some(&r["version"]))
        {
            let sessions = sessions_sample(&report["sessions"], &routes)?;
            check(ordered, 409, ORDER)?;
            current = true;
            write_sample(
                db,
                "access",
                receipt,
                at,
                &json!({"sessions":sessions,"source":source,"routeVersions":versions}),
            )?;
            for s in sessions {
                let peer = peer_id(s["ip"].as_str().unwrap(), reporter);
                let key = format!("{peer}-{}", s["entry"].as_str().unwrap());
                let mut sample = json!({});
                for k in ["latency", "packetLoss", "failureRate", "tcpTimeout"] {
                    if let Some(v) = s.get(k) {
                        sample[k] = v.clone();
                    }
                }
                write_sample(db, "peer", &key, at, &sample)?;
            }
        }
    }
    if current {
        db.execute("INSERT INTO receipts VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET at=excluded.at,digest=excluded.digest",
            params![receipt,at,digest])?;
    }
    Ok(())
}
