use crate::{
    accounts, check,
    tasks::{self, id, rows, Graph},
    validate, Error, Result,
};
use chrono::Utc;
pub use linkscope_notify::billing_period;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::HashSet, fmt::Write, fs, os::unix::fs::DirBuilderExt, path::Path, time::Duration,
};

pub const GIB: f64 = 1_073_741_824.0;
pub const DAY: i64 = 86_400_000;
pub const FRESH: i64 = 15_000;
pub const PRESENCE_DAYS: i64 = 30;
const UTC8: i64 = 480;
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}
pub fn local_minute(at: i64) -> i64 {
    at.div_euclid(60_000) + UTC8
}
pub fn peer_id(ip: &str, reporter: &str) -> String {
    if reporter.starts_with("access.") {
        format!("peer-{reporter}-{ip}")
    } else {
        format!("peer-{ip}")
    }
}

// Match Python json.dumps(sort_keys=True, separators=(',', ':')) for both
// receipts and plan tags. serde_json's default object map is sorted.
pub fn canonical(v: &Value) -> String {
    fn append(s: &mut String, v: &Value) {
        match v {
            Value::Array(a) => {
                s.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    append(s, x);
                }
                s.push(']');
            }
            Value::Object(o) => {
                s.push('{');
                for (i, (k, x)) in o.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&serde_json::to_string(k).unwrap());
                    s.push(':');
                    append(s, x);
                }
                s.push('}');
            }
            Value::Number(n) if n.is_f64() => {
                // serde_json and Python both round a shortest-decimal tie
                // to even. Rust's Debug rounds it up (common for GiB values).
                let f = n.to_string();
                if let Some((mantissa, exp)) = f.split_once('e') {
                    write!(s, "{mantissa}e{:+03}", exp.parse::<i32>().unwrap()).unwrap();
                } else if let Some(frac) = f.trim_start_matches('-').strip_prefix("0.0000") {
                    // Python switches to exponential notation below 1e-4.
                    let digits = frac.trim_start_matches('0');
                    let exponent = 5 + frac.len() - digits.len();
                    if f.starts_with('-') {
                        s.push('-');
                    }
                    s.push_str(&digits[..1]);
                    if digits.len() > 1 {
                        s.push('.');
                        s.push_str(&digits[1..]);
                    }
                    write!(s, "e-{exponent:02}").unwrap();
                } else {
                    s.push_str(&f);
                }
            }
            _ => write!(s, "{v}").unwrap(),
        }
    }
    let mut s = String::new();
    append(&mut s, v);
    if s.is_ascii() && !s.contains('\x7f') {
        return s;
    }
    let mut escaped = String::new();
    for unit in s.encode_utf16() {
        if unit < 127 {
            escaped.push(unit as u8 as char);
        } else {
            write!(escaped, "\\u{unit:04x}").unwrap();
        }
    }
    escaped
}

pub fn connect(state: &Path) -> Result<Connection> {
    let db = Connection::open(state.join("linkscope.sqlite3"))?;
    db.busy_timeout(Duration::from_secs(8))?;
    Ok(db)
}
pub fn config(db: &Connection) -> Result<(i64, Value)> {
    Ok(
        db.query_row("SELECT rev,body FROM config WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?,
    )
}
pub fn init(state: &Path, seed: Option<&Path>) -> Result<Connection> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state.join("tokens"))?;
    let mut db = connect(state)?;
    db.execute_batch(include_str!("schema.sql"))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM latest WHERE kind='summary'", [])?;
    tx.execute(
        "INSERT OR IGNORE INTO privacy_key VALUES(1,randomblob(32))",
        [],
    )?;
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM config)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        let raw = match seed {
            Some(path) => serde_json::from_slice(&fs::read(path)?)?,
            None => json!({"nodes":[],"links":[],"routes":[]}),
        };
        let cfg = validate::topology(&raw)?;
        tasks::distinct_route_tests(&cfg)?;
        tx.execute("INSERT INTO config VALUES(1,1,?)", [&cfg])?;
        for n in rows(&cfg, "nodes") {
            tx.execute(
                "INSERT INTO meter(id,used) VALUES(?,?)",
                params![id(n), n["usedGiB"].as_f64().map(|u| u * GIB)],
            )?;
        }
    }
    let (rev, mut cfg) = config(&tx)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        tasks::migrate(&tx, &mut cfg, rev, now_ms())?;
    }
    if version < 2 {
        tx.execute(
            "INSERT OR IGNORE INTO presence
            SELECT kind,id,minute/1440,max(minute),count(DISTINCT minute)
            FROM (SELECT kind,id,at/60000+? AS minute FROM samples
                  WHERE kind IN ('host','host:system','host:simulated'))
            GROUP BY kind,id,minute/1440",
            [UTC8],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO monitoring
            SELECT s.kind,s.id,min(s.at)/60000+?1,
                   CASE WHEN l.id IS NULL THEN max(s.at)/60000+?1+1 END
            FROM samples s LEFT JOIN latest l ON l.kind='host' AND l.kind=s.kind AND l.id=s.id
            WHERE s.kind IN ('host','host:system','host:simulated')
            GROUP BY s.kind,s.id",
            [UTC8],
        )?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    accounts::ensure_tokens(state, &cfg)?;
    tx.commit()?;
    Ok(db)
}

pub fn write_sample(db: &Connection, kind: &str, key: &str, at: i64, body: &Value) -> Result<()> {
    let data = body.to_string();
    db.execute(
        "INSERT OR REPLACE INTO samples VALUES(?,?,?,?)",
        params![kind, key, at, data],
    )?;
    if kind == "host" {
        let minute = local_minute(at);
        db.execute(
            "INSERT INTO presence VALUES('host',?,?,?,1)
            ON CONFLICT(kind,id,day) DO UPDATE SET last=excluded.last,minutes=minutes+1
            WHERE excluded.last>last",
            params![key, minute / 1440, minute],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO monitoring
            SELECT 'host',?1,?2,NULL WHERE NOT EXISTS
            (SELECT 1 FROM monitoring WHERE kind='host' AND id=?1 AND stop IS NULL)",
            params![key, minute],
        )?;
    }
    if kind != "summary" {
        db.execute("INSERT INTO latest VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET at=excluded.at,body=excluded.body",
            params![kind,key,at,data])?;
    }
    Ok(())
}

// Archived link/route samples are flat. Python compares their numbers by
// value, so 4 and 4.0 agree. Never round large integers to f64 to compare.
fn same_measurement(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    let equal = |left: &Value, right: &Value| {
        if left == right {
            return true;
        }
        let (int, real) = if left.is_f64() {
            (right, left)
        } else {
            (left, right)
        };
        let (Some(i), Some(f)) = (int.as_i64(), real.as_f64()) else {
            return false;
        };
        real.is_f64() && f.fract() == 0.0 && i as i128 == f as i128
    };
    a.len() == b.len() && a.iter().all(|(k, x)| b.get(k).is_some_and(|y| equal(x, y)))
}

pub fn historical(db: &Connection, kind: &str, key: &str, at: i64, body: &Value) -> Result<()> {
    if db.execute(
        "INSERT OR IGNORE INTO samples VALUES(?,?,?,?)",
        params![kind, key, at, body],
    )? == 0
    {
        let previous: Value = db.query_row(
            "SELECT body FROM samples WHERE kind=? AND id=? AND at=?",
            params![kind, key, at],
            |r| r.get(0),
        )?;
        check(
            same_measurement(&previous, body),
            409,
            "A different measurement already exists at this time",
        )?;
    }
    Ok(())
}

fn retire_grants(db: &Connection, old: &Graph, new: &Graph) -> Result<()> {
    let retired: HashSet<_> = old
        .routes
        .iter()
        .filter(|(k, r)| {
            r["testSource"] == "system"
                && new
                    .routes
                    .get(**k)
                    .is_none_or(|n| n["testSource"] != "system")
        })
        .map(|(k, _)| *k)
        .collect();
    if retired.is_empty() {
        return Ok(());
    }
    let mut stmt = db.prepare("SELECT id,routes FROM access_collectors")?;
    let grants = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Value>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (collector, allowed) in grants {
        let mut scope: Vec<String> = serde_json::from_value(allowed)?;
        let initial = scope.len();
        scope.retain(|k| !retired.contains(k.as_str()));
        if initial != scope.len() {
            db.execute(
                "UPDATE access_collectors SET routes=? WHERE id=?",
                params![json!(scope), collector],
            )?;
            db.execute(
                "DELETE FROM latest WHERE kind='access' AND id=?",
                [collector],
            )?;
        }
    }
    Ok(())
}

fn retire_host(db: &Connection, state: &Path, before: &Value, next: Option<&Value>) -> Result<()> {
    let key = id(before);
    if let Some(n) = next {
        if n["kind"] == before["kind"] && n["source"] == before["source"] {
            return Ok(());
        }
        db.execute("UPDATE monitoring SET stop=max(?1, (SELECT at/60000+?2+1 FROM latest WHERE kind='host' AND id=?3))
            WHERE kind='host' AND id=?3 AND stop IS NULL",params![local_minute(now_ms()),UTC8,key])?;
        let from = before["source"].as_str().unwrap_or("system");
        let to = n["source"].as_str().unwrap_or("system");
        if from != to {
            for table in ["samples", "presence", "monitoring"] {
                db.execute(
                    &format!("UPDATE {table} SET kind=? WHERE kind='host' AND id=?"),
                    params![format!("host:{from}"), key],
                )?;
                db.execute(
                    &format!("UPDATE {table} SET kind='host' WHERE kind=? AND id=?"),
                    params![format!("host:{to}"), key],
                )?;
            }
        }
        db.execute("UPDATE meter SET tx=NULL,rx=NULL WHERE id=?", [key])?;
    } else {
        db.execute(
            "DELETE FROM samples WHERE kind IN ('host','host:system','host:simulated') AND id=?",
            [key],
        )?;
        for table in ["presence", "monitoring", "meter", "billing"] {
            db.execute(&format!("DELETE FROM {table} WHERE id=?"), [key])?;
        }
    }
    db.execute("DELETE FROM latest WHERE kind='host' AND id=?", [key])?;
    db.execute("DELETE FROM events WHERE kind='host' AND id=?", [key])?;
    db.execute("DELETE FROM receipts WHERE id=?", [key])?;
    if before["kind"] == "agent" || next.is_none() {
        accounts::remove_token(state, key)?;
    }
    Ok(())
}

// Caller holds BEGIN IMMEDIATE, including the revision check and all archives.
pub fn save_config(db: &Connection, state: &Path, incoming: &Value) -> Result<()> {
    let mut cfg = validate::topology(incoming)?;
    let (rev, previous) = config(db)?;
    check(
        incoming["revision"] == rev,
        409,
        "The configuration changed elsewhere. Reload before editing.",
    )?;
    let old = Graph::new(&previous);
    let reset = incoming
        .get("resetUsage")
        .map(|v| validate::items(v, "usage adjustment", 256))
        .transpose()?
        .unwrap_or_default();
    let confirmed = incoming
        .get("bindProxy")
        .map(|v| validate::items(v, "route test proxy", 256))
        .transpose()?
        .unwrap_or_default();
    check(
        confirmed
            .iter()
            .all(|k| rows(&cfg, "routes").iter().any(|r| k == &r["id"])),
        400,
        "Invalid test proxy binding",
    )?;
    tasks::revise(db, &previous, &mut cfg, rev + 1, now_ms(), confirmed)?;
    tasks::distinct_route_tests(&cfg)?;
    let new = Graph::new(&cfg);
    for n in rows(&cfg, "nodes") {
        let key = id(n);
        let before = old.nodes.get(key);
        let used = n["usedGiB"].as_f64();
        if before.is_none_or(|b| b["usedGiB"].as_f64() != used) || reset.contains(&n["id"]) {
            db.execute("INSERT INTO meter(id,used) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET used=excluded.used",
                params![key,used.map(|u|u*GIB)])?;
            db.execute("DELETE FROM billing WHERE id=?", [key])?;
        } else if before.is_some_and(|b| n["resetDay"] != b["resetDay"]) {
            db.execute("UPDATE billing SET period=NULL WHERE id=?", [key])?;
        }
    }
    retire_grants(db, &old, &new)?;
    for before in rows(&previous, "nodes") {
        retire_host(db, state, before, new.nodes.get(id(before)).copied())?;
    }
    accounts::ensure_tokens(state, &cfg)?;
    db.execute(
        "UPDATE config SET rev=?,body=? WHERE id=1",
        params![rev + 1, cfg],
    )?;
    Ok(())
}

pub fn meter_update(db: &Connection, node: &Value, h: &Value, at: i64) -> Result<()> {
    let (Some(tx), Some(rx), Some(nic), Some(boot)) = (
        h["txBytes"].as_i64(),
        h["rxBytes"].as_i64(),
        h["nic"].as_str(),
        h["boot"].as_i64().filter(|b| *b != 0),
    ) else {
        return Ok(());
    };
    let key = id(node);
    let last = db
        .query_row(
            "SELECT tx,rx,boot,nic FROM meter WHERE id=? AND tx IS NOT NULL",
            [key],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let (up, down) = match last {
        Some((old_tx, old_rx, b, n)) if nic == n && boot == b => {
            ((tx - old_tx).max(0), (rx - old_rx).max(0))
        }
        Some((_, _, _, n)) if nic == n => (tx, rx),
        _ => (0, 0),
    };
    let period = billing_period(at, node["resetDay"].as_i64());
    let (prior, mut prev_up, mut prev_down) = db
        .query_row("SELECT period,tx,rx FROM billing WHERE id=?", [key], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .optional()?
        .unwrap_or_default();
    let rollover = period.is_some() && prior.is_some() && period != prior;
    if rollover {
        prev_up = 0;
        prev_down = 0;
    }
    let add = |a: i64, b: i64| {
        a.checked_add(b)
            .ok_or_else(|| Error::bad("Traffic counter exceeds SQLite range"))
    };
    let (total_up, total_down) = (add(prev_up, up)?, add(prev_down, down)?);
    let delta = match node["direction"].as_str() {
        Some("up") => up,
        Some("down") => down,
        Some("max") => total_up.max(total_down) - prev_up.max(prev_down),
        _ => add(up, down)?,
    };
    db.execute(
        "INSERT INTO billing VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE
        SET period=excluded.period,tx=excluded.tx,rx=excluded.rx",
        params![key, period, total_up, total_down],
    )?;
    db.execute("UPDATE meter SET used=CASE WHEN ?1 THEN ?2 ELSE used+?2 END,tx=?3,rx=?4,boot=?5,nic=?6 WHERE id=?7",
        params![rollover,delta,tx,rx,boot,nic,key])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_uses_period_totals_and_resets_on_last_day_of_short_month() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute("INSERT INTO meter(id, used) VALUES('edge',0)", [])?;
        let node = json!({"id":"edge","direction":"max","resetDay":31});
        let at = "2026-02-27T23:59:50Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
            .timestamp_millis();
        for (seconds, tx, rx, used, up, down) in [
            (0, 1000, 2000, 0, 0, 0),
            (4, 1040, 2010, 40, 40, 10),
            (8, 1045, 2060, 60, 45, 60),
            (12, 1050, 2061, 5, 5, 1),
        ] {
            meter_update(
                &db,
                &node,
                &json!({"boot":1,"nic":"eth0","txBytes":tx,"rxBytes":rx}),
                at + seconds * 1000,
            )?;
            let totals: (f64, i64, i64) = db.query_row(
                "SELECT m.used,b.tx,b.rx FROM meter m JOIN billing b USING(id)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(totals, (f64::from(used), up, down));
        }
        Ok(())
    }

    #[test]
    fn legacy_migration_is_idempotent_and_does_not_promote_archived_samples() -> Result<()> {
        let state = tempfile::tempdir()?;
        let path = state.path();
        let seed = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/topology.json");
        let db = init(path, Some(&seed))?;
        let (_, mut cfg) = config(&db)?;
        for group in ["links", "routes"] {
            for task in cfg[group].as_array_mut().unwrap() {
                for field in ["allowLocalChecks", "version", "standalone", "testSource"] {
                    task.as_object_mut().unwrap().remove(field);
                }
            }
        }
        db.execute("UPDATE config SET body=?", [cfg])?;
        write_sample(
            &db,
            "route",
            "us-main",
            1000,
            &json!({"source":"simulated","status":"ok","latency":99}),
        )?;
        write_sample(&db, "link", "la-sjc", 1000, &json!({"latency":44}))?;
        for t in [1000, 5000, 125000] {
            write_sample(&db, "host", "local", t, &json!({}))?;
        }
        db.execute_batch("DROP TABLE monitoring; DROP TABLE presence; PRAGMA user_version=0;")?;
        drop(db);
        for _ in 0..2 {
            let db = init(path, None)?;
            let (_, cfg) = config(&db)?;
            let route = Graph::new(&cfg).routes["us-main"];
            assert_eq!(route["testSource"], "simulated");
            assert_eq!(route["allowLocalChecks"], true);
            let versions = tasks::versions(&db, "route", "us-main", &cfg)?;
            assert_eq!(versions[0]["version"], 1);
            assert_eq!(versions[1]["version"], 0);
            assert_eq!(versions[1]["segments"][1]["version"], 0);
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM latest WHERE kind IN ('link','route')",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM samples WHERE id IN ('us-main@0','la-sjc@0')",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            assert_eq!(
                db.query_row("SELECT sum(minutes) FROM presence", [], |r| r
                    .get::<_, i64>(0))?,
                2
            );
            assert_eq!(
                db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))?,
                "ok"
            );
        }
        Ok(())
    }
}
