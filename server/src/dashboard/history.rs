use super::{
    access, id, list,
    timing::{bars, gap, ICMP_LOSS, TCP_TIMEOUT},
};
use crate::{
    check,
    store::{config, now_ms, DAY},
    tasks, Error, Result,
};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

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

    fn detail(&self, db: &Connection, end: i64) -> Result<Vec<u8>> {
        if self.kind == "host" {
            Ok(serde_json::to_vec(&self.averages(db, end)?)?)
        } else {
            bars(db, self, end)
        }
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
        let mut points: Vec<_> = (0..count)
            .map(|i| json!({"t":start+i*step+step/2,"v":null}))
            .collect();
        let mut stmt = db.prepare(&format!(
            "SELECT min(?,(at-?)/?) AS slot,{averages} FROM samples
            WHERE kind='host' AND id=? AND at>? AND at<=? GROUP BY slot"
        ))?;
        let mut rows = stmt.query(params![
            count - 1,
            start + i64::from(self.dial),
            step,
            self.key,
            start,
            end
        ])?;
        while let Some(row) = rows.next()? {
            let slot = row.get::<_, usize>(0)?;
            let mut sample = json!({});
            for (i, &name) in metrics.iter().enumerate() {
                sample[name] = json!(row.get::<_, Option<f64>>(i + 1)?);
            }
            points[slot]["v"] = sample;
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
            format!("SELECT max(at) AS at,body,CAST((at-?3)/?5+0.5 AS INTEGER) AS slot {source} GROUP BY slot")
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
    results: HashMap<Key, Vec<u8>>,
    order: VecDeque<Key>,
    flights: HashMap<Key, Arc<Mutex<()>>>,
    hot: HashMap<Series, i64>,
    queued: HashSet<Key>,
}

#[derive(Default)]
pub struct HistoryCache(Mutex<Cache>);

fn revision(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT rev FROM config WHERE id=1", [], |r| r.get(0))?)
}

fn minute(end: i64) -> i64 {
    ((end + MINUTE - 1) / MINUTE) * MINUTE
}

impl HistoryCache {
    fn get(&self, db: &Connection, series: Series, end: i64, now: i64) -> Result<Vec<u8>> {
        let live = end >= now - MINUTE;
        let at = minute(end.min(now));
        let key = (series, at);
        let cached = {
            let mut cache = self.0.lock().unwrap();
            let mut hit = cache.results.get(&key).cloned();
            if live && (cache.hot.len() < MAX_WARM || cache.hot.contains_key(&key.0)) {
                cache.hot.insert(key.0.clone(), now);
                if hit.is_none() {
                    hit = cache.results.get(&(key.0.clone(), at - MINUTE)).cloned();
                    if hit.is_some() {
                        cache.queued.insert(key.clone());
                    }
                }
            }
            hit
        };
        match cached {
            Some(bytes) => Ok(bytes),
            None => self.compute(db, key),
        }
    }

    fn compute(&self, db: &Connection, key: Key) -> Result<Vec<u8>> {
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
        let result = key.0.detail(db, key.1);
        let mut cache = self.0.lock().unwrap();
        cache.flights.remove(&key);
        let bytes = result?;
        cache.order.push_back(key.clone());
        cache.results.insert(key, bytes.clone());
        if cache.order.len() > 1000 {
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

    fn warm_at(&self, db: &Connection, now: i64) -> Result<()> {
        let end = minute(now);
        let rev = revision(db)?;
        let mut jobs = {
            let mut cache = self.0.lock().unwrap();
            cache
                .hot
                .retain(|series, seen| series.revision == rev && now - *seen <= 10 * MINUTE);
            let mut jobs = std::mem::take(&mut cache.queued);
            jobs.extend(cache.hot.keys().map(|s| (s.clone(), end)));
            jobs.into_iter()
                .filter(|k| cache.hot.contains_key(&k.0) && !cache.results.contains_key(k))
                .collect::<Vec<_>>()
        };
        jobs.sort_by_key(|job| job.1);
        for key in jobs {
            self.compute(db, key)?;
        }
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
) -> Result<Vec<u8>> {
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
            return bars(db, &s, end.min(now));
        }
        s.revision = revision(db)?;
        if let Some(owner) = param("archive") {
            s.archive = true;
            return cache.compute(db, (s, archive_cutoff(db, owner, end)?));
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
    Ok(serde_json::to_vec(&s.samples(
        db,
        end.min(now),
        count,
        raw,
        metric,
    )?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_serves_previous_minute_until_warm_and_expires_old_revisions() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.execute("INSERT INTO config VALUES(1,3,'{}')", [])
            .unwrap();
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
