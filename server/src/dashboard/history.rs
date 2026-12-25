pub(super) mod window;

use super::{
    access, id, list,
    timing::{bars, gap, ICMP_LOSS, TCP_TIMEOUT},
};
use crate::{
    check,
    store::{config, now_ms, DAY},
    tasks, Error, Result,
};
use axum::body::Bytes;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};
use window::{Reading, Windows};

const MINUTE: i64 = 60_000;
const MAX_WARM: usize = 128;

#[derive(Clone, Debug, Default, Hash, Eq, PartialEq)]
pub(super) struct Series {
    revision: i64,
    archive: bool,
    pub kind: String,
    pub key: String,
    pub minutes: i64,
    pub dial: bool,
    pub version: Option<i64>,
    pub carrier: Option<String>,
    pub peer: Option<String>,
    pub step_ms: Option<i64>,
}

impl Series {
    pub fn stored(&self, db: &Connection) -> Result<String> {
        let group = match self.kind.as_str() {
            "link" => "links",
            "route" => "routes",
            "summary" if self.key != "all" => "routes",
            _ => return Ok(self.key.clone()),
        };
        let version = if let Some(v) = self.version {
            v
        } else {
            list(&config(db)?.1[group])
                .iter()
                .find(|i| id(i) == self.key)
                .and_then(|i| i["version"].as_i64())
                .unwrap_or(-1)
        };
        Ok(tasks::series_id(&self.key, version))
    }

    fn detail(&self, db: &Connection, end: i64, windows: Option<&Windows>) -> Result<Vec<u8>> {
        if self.kind != "host" {
            return bars(db, self, end, windows);
        }
        if let Some(cache) = windows.filter(|_| self.dial) {
            return cache.with_rows(
                db,
                self,
                &self.key,
                end,
                "json_extract(body,'$.up'),json_extract(body,'$.down')",
                |rows| self.rates(db, rows, end),
            );
        }
        Ok(serde_json::to_vec(&self.averages(db, end)?)?)
    }

    fn rates(&self, db: &Connection, mut rows: &[Reading], end: i64) -> Result<Vec<u8>> {
        let start = end - DAY;
        let step = self.step_ms.unwrap_or(3_600_000);
        let mut points = Vec::with_capacity((DAY / step) as usize);
        for i in 0..DAY / step {
            let right = start + (i + 1) * step;
            let (bucket, rest) = rows.split_at(rows.partition_point(|r| r.at <= right));
            rows = rest;
            let mut sample = Value::Null;
            if !bucket.is_empty() {
                for (col, field) in ["up", "down"].iter().enumerate() {
                    let mut sum = super::Sum::default();
                    let mut n = 0;
                    for value in bucket.iter().filter_map(|r| r.values[col]) {
                        sum.add(value);
                        n += 1;
                    }
                    // SQLite avg uses compensated addition after its integer
                    // prefix. Keep SQLite's integer path for very large totals.
                    if sum.total() >= (1_u64 << 52) as f64 {
                        return Ok(serde_json::to_vec(&self.averages(db, end)?)?);
                    }
                    sample[*field] = json!((n > 0).then(|| sum.total() / n as f64));
                }
            }
            points.push(json!({"t":right-step/2,"v":sample}));
        }
        Ok(serde_json::to_vec(
            &json!({"start":start,"end":end,"step":step,"points":points}),
        )?)
    }

    fn averages(&self, db: &Connection, end: i64) -> Result<Value> {
        let start = end - DAY;
        let step = self
            .step_ms
            .unwrap_or(if self.dial { 3_600_000 } else { 1_800_000 });
        let count = DAY / step;
        let metrics: &[&str] = if self.dial {
            &["up", "down"]
        } else {
            &["cpu", "ram", "disk", "up", "down"]
        };
        let averages = metrics
            .iter()
            .map(|m| format!("avg(json_extract(body,'$.{m}'))"))
            .collect::<Vec<_>>()
            .join(",");
        // Range scans use (kind,id,at). Grouping on a computed slot would
        // copy every host JSON into a temporary sorter before extracting it.
        let mut stmt = db.prepare(&format!(
            "SELECT count(*),{averages} FROM samples
             WHERE kind='host' AND id=? AND at>? AND at<=?"
        ))?;
        let mut points = Vec::with_capacity(count as usize);
        let mut left = start;
        for slot in 0..count {
            // A dial includes the right edge. Detail averages put internal
            // ticks in the next slot. Both exclude start and include end.
            let right = start + (slot + 1) * step - i64::from(!self.dial && slot + 1 < count);
            let sample = stmt.query_row(params![self.key, left, right], |row| {
                if row.get::<_, i64>(0)? == 0 {
                    return Ok(Value::Null);
                }
                let mut sample = json!({});
                for (i, &name) in metrics.iter().enumerate() {
                    sample[name] = json!(row.get::<_, Option<f64>>(i + 1)?);
                }
                Ok(sample)
            })?;
            points.push(json!({"t":start+slot*step+step/2,"v":sample}));
            left = right;
        }
        let mut response = json!({"start":start,"end":end,"step":step});
        response["points"] = Value::Array(points);
        Ok(response)
    }

    fn samples(
        &self,
        db: &Connection,
        end: i64,
        count: usize,
        raw: bool,
        metric: Option<&str>,
    ) -> Result<Value> {
        let stored = self.stored(db)?;
        let span = self.minutes * MINUTE;
        let start = end - span;
        let step = span as f64 / (count - 1) as f64;
        let source = "FROM samples WHERE kind=?1 AND id=?2 AND at BETWEEN ?3 AND ?4";
        let mut query = if raw {
            format!("SELECT at,body,NULL AS slot {source} ORDER BY at")
        } else {
            // Group only index entries. Fetch the winning JSON once per
            // slot, or skip the body entirely for a derived rate.
            let body = if metric.is_some() {
                "NULL"
            } else {
                "(SELECT body FROM samples WHERE kind=?1 AND id=?2 AND at=chosen.at)"
            };
            format!(
                "SELECT chosen.at,{body},chosen.slot FROM (
                SELECT max(at) AS at,CAST((at-?3)/?5+0.5 AS INTEGER) AS slot
                {source} GROUP BY slot) AS chosen"
            )
        };
        // Compute timeout/loss from original samples even when the one-minute
        // lookback starts before the visible range.
        if let Some(field) = metric {
            let outcome = if field == "tcpLoss" {
                TCP_TIMEOUT
            } else {
                ICMP_LOSS
            };
            query=format!("SELECT p.*,(SELECT avg({outcome}) FROM samples WHERE kind=?1
                AND id=?2 AND at>p.at-60000 AND at<=p.at) AS rate FROM ({query}) AS p ORDER BY p.at");
        }
        let mut stmt = db.prepare(&query)?;
        let mut rows = if raw {
            stmt.query(params![self.kind, stored, start, end])?
        } else {
            stmt.query(params![self.kind, stored, start, end, step])?
        };
        let mut points = if raw {
            vec![json!({"t":start,"v":null})]
        } else {
            (0..count)
                .map(
                    |i| json!({"t":(start as f64+i as f64*step).round_ties_even() as i64,"v":null}),
                )
                .collect()
        };
        let mut previous = None;
        while let Some(row) = rows.next()? {
            let at = row.get::<_, i64>(0)?;
            let sample = if let Some(field) = metric {
                json!({(field):row.get::<_,Option<f64>>(3)?})
            } else {
                row.get::<_, Value>(1)?
            };
            if raw {
                if let Some(before) = previous {
                    if at - before > gap(&self.kind) {
                        points.push(json!({"t":(before+at)/2,"v":null}));
                    }
                }
                previous = Some(at);
                points.push(json!({"t":at,"at":at,"v":sample}));
            } else {
                let p = &mut points[row.get::<_, usize>(2)?];
                p["v"] = sample;
                p["at"] = json!(at);
            }
        }
        if raw {
            points.push(json!({"t":end,"v":null}));
        }
        Ok(Value::Array(points))
    }
}

pub(super) fn trend(db: &Connection, key: &str, end: i64, version: Option<i64>) -> Result<Value> {
    Series {
        kind: "summary".into(),
        key: key.into(),
        version,
        minutes: 60,
        ..Series::default()
    }
    .samples(db, end, 22, false, None)
}

type Key = (Series, i64);

#[derive(Default)]
struct Cache {
    // Serialized JSON keeps a week of individual points compact between requests.
    results: HashMap<Key, Bytes>,
    order: VecDeque<Key>,
    flights: HashMap<Key, Arc<Mutex<()>>>,
    hot: HashMap<Series, i64>,
    queued: HashSet<Key>,
    warmed: Option<i64>,
}

#[derive(Default)]
pub struct HistoryCache(Mutex<Cache>, Windows);

fn revision(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT rev FROM config WHERE id=1", [], |r| r.get(0))?)
}

fn minute(end: i64) -> i64 {
    ((end + MINUTE - 1) / MINUTE) * MINUTE
}

impl HistoryCache {
    fn get(&self, db: &Connection, series: Series, end: i64, now: i64) -> Result<Bytes> {
        let live = end >= now - MINUTE;
        let at = minute(end.min(now));
        let key = (series, at);
        let (cached, tracked) = {
            let mut cache = self.0.lock().unwrap();
            let mut hit = cache.results.get(&key).cloned();
            let tracked = live && (cache.hot.len() < MAX_WARM || cache.hot.contains_key(&key.0));
            if tracked {
                if cache.hot.insert(key.0.clone(), now).is_none() && at < minute(now) {
                    // A delayed first poll registered a key for the preceding minute.
                    cache.warmed = None;
                }
                if hit.is_none() {
                    hit = cache.results.get(&(key.0.clone(), at - MINUTE)).cloned();
                    if hit.is_some() {
                        cache.queued.insert(key.clone());
                    }
                }
            }
            (hit, tracked)
        };
        match cached {
            Some(bytes) => Ok(bytes),
            None => self.compute(db, key, tracked),
        }
    }

    fn compute(&self, db: &Connection, key: Key, live: bool) -> Result<Bytes> {
        let flight = self
            .0
            .lock()
            .unwrap()
            .flights
            .entry(key.clone())
            .or_default()
            .clone();
        let _permit = flight.lock().unwrap();
        let cached = self.0.lock().unwrap().results.get(&key).cloned();
        if let Some(bytes) = cached {
            self.0.lock().unwrap().flights.remove(&key);
            return Ok(bytes);
        }
        // Never hold the cache lock over a query. Concurrent readers of the
        // same minute wait only on that series' flight.
        let result = key.0.detail(db, key.1, live.then_some(&self.1));
        let mut cache = self.0.lock().unwrap();
        cache.flights.remove(&key);
        let bytes = Bytes::from(result?);
        cache.order.push_back(key.clone());
        cache.results.insert(key, bytes.clone());
        if cache.order.len() > 1000 {
            cache.warmed = None;
            for _ in 0..500 {
                let oldest = cache.order.pop_front().unwrap();
                cache.results.remove(&oldest);
            }
        }
        Ok(bytes)
    }

    pub fn warm_once(&self, db: &Connection) -> Result<()> {
        self.warm_at(db, now_ms())
    }

    pub fn next_check() -> std::time::Duration {
        // Exact minute ticks still belong to the preceding window. Check
        // just after rollover even when the last batch shifted the timer.
        let now = now_ms();
        std::time::Duration::from_millis((minute(now) + 1 - now).min(2000) as u64)
    }

    fn warm_at(&self, db: &Connection, now: i64) -> Result<()> {
        let end = minute(now);
        {
            let cache = self.0.lock().unwrap();
            if cache.hot.is_empty() || (cache.warmed == Some(end) && cache.queued.is_empty()) {
                return Ok(());
            }
        }
        let rev = revision(db)?;
        let jobs = {
            let mut cache = self.0.lock().unwrap();
            cache
                .hot
                .retain(|series, seen| series.revision == rev && now - *seen <= 10 * MINUTE);
            self.1.expire(rev, now, cache.hot.is_empty());
            // Refresh requests that fell back first, then the most recently
            // viewed paths. Keep all ten minutes of hot keys eligible.
            let queued = std::mem::take(&mut cache.queued);
            let mut jobs: Vec<_> = queued
                .iter()
                .cloned()
                .chain(
                    cache
                        .hot
                        .keys()
                        .map(|s| (s.clone(), end))
                        .filter(|k| !queued.contains(k)),
                )
                .filter(|k| cache.hot.contains_key(&k.0) && !cache.results.contains_key(k))
                .collect();
            jobs.sort_by_key(|k| (!queued.contains(k), std::cmp::Reverse(cache.hot[&k.0]), k.1));
            cache.warmed = Some(end);
            jobs
        };
        for key in jobs {
            if let Err(error) = self.warm_series(db, key) {
                self.0.lock().unwrap().warmed = None;
                return Err(error);
            }
        }
        Ok(())
    }

    fn warm_series(&self, db: &Connection, key: Key) -> Result<()> {
        // Every bucket sees the same snapshot, without pinning the WAL
        // across the whole batch or publishing a reconfigured path.
        let tx = db.unchecked_transaction()?;
        if revision(&tx)? == key.0.revision {
            self.compute(&tx, key, true)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn archive_cutoff(db: &Connection, archive: &str, end: i64) -> Result<i64> {
    static OWNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(route|link)/([a-z][a-z0-9_-]{0,39})/([0-9]{1,15})$").unwrap()
    });
    let m = OWNER
        .captures(archive)
        .ok_or_else(|| Error::bad("Invalid history archive query"))?;
    let (kind, key, version) = (&m[1], &m[2], m[3].parse::<i64>().unwrap());
    let closed = db
        .query_row(
            "SELECT closed FROM task_history WHERE kind=? AND id=? AND version=?",
            params![kind, key, version],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::new(404, "History has expired for this measurement version"))?;
    tasks::archive_end(db, kind, key, version, closed, Some(end))
}

pub fn history_request(
    db: &Connection,
    cache: &HistoryCache,
    params: &HashMap<String, String>,
    viewer_key: Option<&[u8]>,
) -> Result<Bytes> {
    let param = |key: &str| {
        params
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let kind = param("kind").unwrap_or("");
    let key = param("id").unwrap_or("");
    let resolution = param("resolution").unwrap_or("");
    let dial = resolution == "dial";
    let span = param("minutes").unwrap_or("5");
    let decimal = |s: &str, max: usize| s.len() <= max && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(v) = param("version") {
        check(
            decimal(v, 15) && matches!(kind, "link" | "route" | "summary"),
            400,
            "Invalid history version",
        )?;
    }
    check(
        matches!(
            kind,
            "host" | "link" | "peer" | "route" | "reference" | "summary"
        ) && (1..=160).contains(&key.chars().count())
            && (matches!(span, "5" | "60" | "1440") || (dial && span == "10080"))
            && param("end").is_none_or(|end| decimal(end, 13)),
        400,
        "Invalid history query",
    )?;
    let now = now_ms();
    let end = param("end").map_or(now, |v| v.parse().unwrap());
    let step = param("step");
    check(
        step.is_none() || (dial && span == "1440" && step == Some("300")),
        400,
        "Invalid history step",
    )?;
    let resolve = |raw: &str| match viewer_key {
        Some(secret) => access::resolve(db, raw, secret)?
            .ok_or_else(|| Error::new(404, "Access record not found")),
        None => Ok(raw.to_owned()),
    };
    let mut s = Series {
        kind: kind.to_owned(),
        key: if kind == "peer" {
            resolve(key)?
        } else {
            key.to_owned()
        },
        version: param("version").map(|v| v.parse().unwrap()),
        minutes: span.parse().unwrap(),
        dial,
        step_ms: step.map(|_| 300_000),
        ..Series::default()
    };
    if dial {
        check(
            (span == "60" && kind != "host")
                || (span == "1440" && matches!(kind, "link" | "reference" | "peer" | "host"))
                || (span == "10080" && matches!(kind, "link" | "reference")),
            400,
            "Invalid time range for this dial",
        )?;
        check(
            kind == "summary" || (param("peer").is_none() && param("carrier").is_none()),
            400,
            "Only routes support entry selection",
        )?;
        if let Some(peer) = param("peer") {
            check(
                peer.chars().count() <= 160 && param("carrier").is_none(),
                400,
                "Invalid route entry",
            )?;
            s.peer = Some(resolve(peer)?);
        }
    }
    if resolution == "averages" || (dial && kind == "host") {
        check(
            kind == "host" && span == "1440",
            400,
            "Invalid host averages query",
        )?;
        s.revision = revision(db)?;
        return cache.get(db, s, end, now);
    }
    if resolution == "bars" || dial {
        static CARRIER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:/-]{1,120}$").unwrap());
        check(
            kind != "host"
                && !(kind == "summary" && key == "all")
                && param("carrier").is_none_or(|v| kind == "summary" && CARRIER.is_match(v)),
            400,
            "Invalid history bar query",
        )?;
        s.carrier = param("carrier").map(str::to_owned);
        if span == "5" {
            return bars(db, &s, end.min(now), None).map(Bytes::from);
        }
        s.revision = revision(db)?;
        if let Some(owner) = param("archive") {
            s.archive = true;
            return cache.compute(db, (s, archive_cutoff(db, owner, end)?), false);
        }
        return cache.get(db, s, end, now);
    }
    let metric = param("metric");
    check(
        metric.is_none()
            || (metric == Some("tcpLoss") && matches!(kind, "link" | "peer"))
            || (metric == Some("loss") && kind == "reference"),
        400,
        "Invalid history rate metric",
    )?;
    let count = match span {
        "5" => 61,
        "60" if kind == "summary" && resolution == "trend" => 22,
        "60" => 121,
        _ => 289,
    };
    let raw = resolution == "samples"
        && (span == "5" || (span == "60" && matches!(kind, "link" | "route" | "reference")));
    Ok(Bytes::from(serde_json::to_vec(&s.samples(
        db,
        end.min(now),
        count,
        raw,
        metric,
    )?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.execute("INSERT INTO config VALUES(1,3,'{}')", [])
            .unwrap();
        db
    }

    #[test]
    fn live_windows_match_full_scans_across_rollovers_and_late_reports() {
        let db = fixture();
        let cache = HistoryCache::default();
        let end = 2 * DAY;
        let mut series = Vec::new();
        for (kind, key, stored) in [
            ("host", "a", "a"),
            ("link", "hop", "hop@2"),
            ("reference", "a/zj-ct-icmp", "a/zj-ct-icmp"),
        ] {
            let write = |at, sample: Value| {
                db.execute(
                    "INSERT INTO samples VALUES(?,?,?,?)",
                    params![kind, stored, at, sample],
                )
                .unwrap();
            };
            // Exact boundaries, empty slots, present but null, and different
            // numbers of valid readings for each metric.
            for (at, n) in [
                (DAY, 0),
                (DAY + 1, 1),
                (DAY + MINUTE, 2),
                (DAY + 300_000, 3),
                (DAY + 300_001, 4),
                (DAY + 3_600_000, 5),
                (end - 9 * MINUTE, 6),
                (end - 8 * MINUTE, 7),
                (end - 3 * MINUTE, 8),
                (end - 1, 9),
                (end, 10),
            ] {
                let v = (n % 4 != 0).then_some(n as f64 / 7.0);
                write(
                    at,
                    json!({"up":v,"down":n,"latency":v,"packetLoss":if n%3==0 {33.3} else {0.0}}),
                );
            }
            write(end - 1_800_000, json!({}));
            for step in [None, Some(300_000)] {
                let s = Series {
                    revision: 3,
                    kind: kind.into(),
                    key: key.into(),
                    minutes: 1440,
                    dial: true,
                    version: (kind == "link").then_some(2),
                    step_ms: step,
                    ..Series::default()
                };
                assert_eq!(
                    cache.get(&db, s.clone(), end, end).unwrap().as_ref(),
                    s.detail(&db, end, None).unwrap()
                );
                series.push(s);
            }
            // Older than the latest result and within the accepted report window.
            write(
                end - 5 * MINUTE - 59_999,
                json!({"up":17.75,"latency":13,"packetLoss":100}),
            );
            write(
                end + 2,
                json!({"up":5.5,"down":0,"latency":60,"packetLoss":0}),
            );
        }
        for n in 1..=12 {
            let now = end + (n - 1) * MINUTE + 1;
            cache.warm_at(&db, now).unwrap();
            for s in &series {
                assert_eq!(
                    cache.get(&db, s.clone(), now, now).unwrap().as_ref(),
                    s.detail(&db, minute(now), None).unwrap(),
                    "{s:?} minute {n}"
                );
            }
        }
        db.execute("UPDATE config SET rev=4", []).unwrap();
        db.execute("DELETE FROM samples WHERE kind='host'", [])
            .unwrap();
        let new = Series {
            revision: 4,
            ..series[0].clone()
        };
        let now = end + 12 * MINUTE;
        assert_eq!(
            cache.get(&db, new.clone(), now, now).unwrap().as_ref(),
            new.detail(&db, now, None).unwrap()
        );
        cache.warm_at(&db, now + 11 * MINUTE).unwrap();
        assert!(cache.0.lock().unwrap().hot.is_empty());
    }

    #[test]
    fn host_means_preserve_sqlite_bucket_edges_and_numbers() {
        let db = fixture();
        let end = 2 * DAY;
        let mut insert = db
            .prepare("INSERT INTO samples VALUES('host','a',?,?)")
            .unwrap();
        for n in (0..=17280).rev() {
            let at = DAY + n * 5000;
            let up = (n % 13 != 0).then_some((n % 137) as f64 / (n + 1) as f64);
            insert
                .execute(params![at, json!({"cpu":n%100,"up":up,"down":n%7})])
                .unwrap();
        }
        for (dial, step) in [(true, 300_000), (true, 3_600_000), (false, 1_800_000)] {
            let s = Series {
                revision: 3,
                kind: "host".into(),
                key: "a".into(),
                minutes: 1440,
                dial,
                step_ms: (step == 300_000).then_some(step),
                ..Series::default()
            };
            let windows = Windows::default();
            let scanned = s.averages(&db, end).unwrap();
            let actual: Value =
                serde_json::from_slice(&s.detail(&db, end, Some(&windows)).unwrap()).unwrap();
            let mut stmt = db
                .prepare(
                    "SELECT min(?,(at-?)/?) AS slot,avg(json_extract(body,'$.up')),
                     avg(json_extract(body,'$.down')) FROM samples
                     WHERE kind='host' AND id='a' AND at>? AND at<=? GROUP BY slot",
                )
                .unwrap();
            let mut rows = stmt
                .query(params![
                    DAY / step - 1,
                    DAY + i64::from(dial),
                    step,
                    DAY,
                    end
                ])
                .unwrap();
            while let Some(row) = rows.next().unwrap() {
                let slot: usize = row.get(0).unwrap();
                for (i, field) in ["up", "down"].iter().enumerate() {
                    let expected = row.get::<_, f64>(i + 1).unwrap();
                    assert_eq!(actual["points"][slot]["v"][*field], expected);
                    assert_eq!(scanned["points"][slot]["v"][*field], expected);
                }
            }
        }
    }

    #[test]
    fn large_integer_rates_keep_sqlite_precision() {
        let db = fixture();
        let s = Series {
            kind: "host".into(),
            key: "a".into(),
            minutes: 1440,
            dial: true,
            ..Series::default()
        };
        for (at, up) in [(1, 1_000_000_000_000_000_063_i64), (2, 2)] {
            db.execute(
                "INSERT INTO samples VALUES('host','a',?,?)",
                params![at, json!({"up":up})],
            )
            .unwrap();
        }
        assert_eq!(
            s.detail(&db, DAY, Some(&Windows::default())).unwrap(),
            s.detail(&db, DAY, None).unwrap()
        );
    }

    #[test]
    fn cache_serves_previous_minute_until_warm_and_expires_old_revisions() {
        let db = fixture();
        let cache = HistoryCache::default();
        let host = Series {
            revision: 3,
            kind: "host".into(),
            key: "a".into(),
            minutes: 1440,
            ..Series::default()
        };
        let read = |at| {
            let body = cache.get(&db, host.clone(), at, at).unwrap();
            serde_json::from_slice::<Value>(&body).unwrap()["end"]
                .as_i64()
                .unwrap()
        };
        assert_eq!(read(600_005), 660_000);
        assert_eq!(read(660_005), 660_000);
        cache.warm_at(&db, 660_005).unwrap();
        assert_eq!(read(660_005), 720_000);
        db.execute("UPDATE config SET rev=4", []).unwrap();
        cache.warm_at(&db, 720_005).unwrap();
        assert!(cache.0.lock().unwrap().hot.is_empty());
    }
}
