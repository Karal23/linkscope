//! Latency baselines, per-round quality and the detail bars shared by the dials.
use super::{
    history::{window::Windows, Series},
    id, text, LATENCY_FRESH,
};
use crate::{
    store::{config, DAY, FRESH},
    tasks, Result,
};
use regex::Regex;
use rusqlite::{params, Connection};
use serde::{ser::SerializeSeq, Serialize, Serializer};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

pub(super) const TCP_TIMEOUT:&str = "coalesce(json_extract(body,'$.tcpTimeout'),
    CASE WHEN json_extract(body,'$.latency') IS NOT NULL AND json_extract(body,'$.failureRate')=0 THEN 0 END)";
pub(super) const ICMP_LOSS: &str = "json_extract(body,'$.packetLoss')";

pub(super) fn median(sorted: &[f64]) -> Option<f64> {
    let n = sorted.len();
    (n > 0).then(|| (sorted[(n - 1) / 2] + sorted[n / 2]) / 2.)
}

pub(super) fn elevated_at(baseline: Option<f64>) -> Option<f64> {
    baseline.map(|b| (b * 1.5).max(b + 5.))
}

type Cache = HashMap<(String, String, String, String), (i64, Option<f64>)>;
static BASELINES: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

pub(super) struct Baselines<'a> {
    db: &'a Connection,
    end: i64,
    budget: Option<usize>,
}

impl<'a> Baselines<'a> {
    pub fn new(db: &'a Connection, end: i64, budget: Option<usize>) -> Self {
        Self { db, end, budget }
    }

    /// Sample the first 30 s of each five-minute slice. A baseline needs twelve
    /// distinct slices, regardless of how many rounds were in any one slice.
    pub fn get(&mut self, kind: &str, key: &str, path: &str) -> Result<Option<f64>> {
        let file = self.db.path().unwrap_or_default();
        let slot = (
            file.to_owned(),
            kind.to_owned(),
            key.to_owned(),
            path.to_owned(),
        );
        let cached = BASELINES.lock().unwrap().get(&slot).copied();
        if let Some((at, value)) = cached {
            if (0..600_000).contains(&(self.end - at)) {
                return Ok(value);
            }
        }
        if let Some(left) = &mut self.budget {
            if *left == 0 {
                return Ok(cached.and_then(|v| v.1));
            }
            *left -= 1;
        }
        let mut stmt=self.db.prepare("SELECT at/300000, json_extract(body,?) AS v FROM samples
            WHERE kind=? AND id=? AND at>? AND at<=? AND at%300000<30000 AND v IS NOT NULL ORDER BY at")?;
        let mut rows = stmt.query(params![path, kind, key, self.end - DAY, self.end])?;
        let mut values = Vec::new();
        let mut previous = None;
        let mut slices = 0;
        while let Some(row) = rows.next()? {
            let slice = row.get::<_, i64>(0)?;
            if previous != Some(slice) {
                slices += 1;
                previous = Some(slice);
            }
            values.push(row.get::<_, f64>(1)?);
        }
        let value = if slices >= 12 {
            values.sort_unstable_by(f64::total_cmp);
            median(&values)
        } else {
            None
        };
        if !file.is_empty() {
            let mut cache = BASELINES.lock().unwrap();
            if cache.len() > 4000 {
                cache.clear();
            }
            cache.insert(slot, (self.end, value));
        }
        Ok(value)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Round {
    at: i64,
    latency: Option<f64>,
    loss: Option<f64>,
    regional: bool,
    pub alert: Option<&'static str>,
}

impl Round {
    pub fn new(at: i64, latency: Option<f64>, loss: Option<f64>) -> Self {
        Self {
            at,
            latency,
            loss,
            regional: false,
            alert: None,
        }
    }
}

fn transition(window: &[f64]) -> Option<bool> {
    if window.last() == Some(&100.) || window.iter().filter(|&&v| v > 0.).count() >= 3 {
        Some(true)
    } else if window.ends_with(&[0.; 3]) {
        Some(false)
    } else {
        None
    }
}

/// Restore the incident at the left edge by reading back to a known state.
/// The current snapshot and all zoom levels replay the same state machine.
pub(super) fn loss_alerts(db: &Connection, key: &str, rounds: &mut [Round]) -> Result<()> {
    let Some(first) = rounds.first() else {
        return Ok(());
    };
    let mut prev = first.at;
    let mut prefix = Vec::new();
    let mut stmt=db.prepare(&format!("SELECT at,{ICMP_LOSS} FROM samples WHERE kind='reference' AND id=? AND at<? ORDER BY at DESC"))?;
    let mut rows = stmt.query(params![key, prev])?;
    let mut window = Vec::with_capacity(5);
    while let Some(row) = rows.next()? {
        let at = row.get::<_, i64>(0)?;
        let Some(loss) = row.get::<_, Option<f64>>(1)? else {
            break;
        };
        if prev - at > LATENCY_FRESH {
            break;
        }
        prev = at;
        prefix.push(Round::new(at, None, Some(loss)));
        if window.len() == 5 {
            window.remove(0);
        }
        window.push(loss);
        if transition(&window).is_some() {
            break;
        }
    }
    let mut active = false;
    window.clear();
    for r in prefix.iter_mut().rev().chain(rounds) {
        r.regional = true;
        if r.loss.is_none() || r.at - prev > LATENCY_FRESH {
            active = false;
            window.clear();
        }
        prev = r.at;
        if let Some(loss) = r.loss {
            if window.len() == 5 {
                window.remove(0);
            }
            window.push(loss);
            if let Some(state) = transition(&window) {
                active = state;
            }
            r.alert = Some(if window.ends_with(&[100.; 2]) {
                "critical"
            } else if active {
                "warning"
            } else {
                "normal"
            });
        }
    }
    Ok(())
}

fn latency_rows(
    db: &Connection,
    kind: &str,
    key: &str,
    start: i64,
    end: i64,
    path: &str,
    day: Option<(&Windows, &Series)>,
) -> Result<Vec<Round>> {
    let regional =
        kind == "reference" && (key.ends_with("/zj-ct-icmp") || key.ends_with("/zj-cu-icmp"));
    let loss = if kind == "summary" {
        "NULL".into()
    } else if regional {
        ICMP_LOSS.into()
    } else {
        format!("coalesce({ICMP_LOSS},{TCP_TIMEOUT})")
    };
    let mut rounds = if let Some((windows, series)) = day {
        windows.with_rows(
            db,
            series,
            key,
            end,
            &format!("json_extract(body,'$.latency'),{loss}"),
            |rows| {
                Ok(rows
                    .iter()
                    .map(|r| Round::new(r.at, r.values[0], r.values[1]))
                    .collect::<Vec<_>>())
            },
        )?
    } else {
        let mut stmt = db.prepare(&format!(
            "SELECT at,json_extract(body,?),{loss} FROM samples
        WHERE kind=? AND id=? AND at>? AND at<=? ORDER BY at"
        ))?;
        let output = stmt
            .query_map(params![path, kind, key, start, end], |r| {
                Ok(Round::new(r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        output
    };
    if regional {
        loss_alerts(db, key, &mut rounds)?;
    }
    Ok(rounds)
}

#[derive(Default)]
struct Stats {
    values: Vec<f64>,
    loss_total: super::Sum,
    loss_samples: usize,
    lossy: usize,
    high: usize,
    warning: bool,
    critical: bool,
}

impl Stats {
    fn new(rows: &[Round], threshold: Option<f64>, probed: bool) -> Self {
        let mut stats = Self::default();
        for r in rows {
            if let Some(v) = r.latency {
                stats.values.push(v);
                if threshold.is_some_and(|t| v >= t) {
                    stats.high += 1;
                }
            }
            if let Some(loss) = r.loss {
                stats.loss_samples += 1;
                stats.loss_total.add(loss);
            }
            if (probed && r.latency.is_none()) || r.loss.unwrap_or(0.) > 0. {
                stats.lossy += 1;
            }
            stats.warning |= r.alert == Some("warning");
            stats.critical |= r.alert == Some("critical");
        }
        stats.values.sort_unstable_by(f64::total_cmp);
        stats
    }

    fn loss(&self) -> Option<f64> {
        (self.loss_samples > 0).then(|| {
            format!("{:.2}", self.loss_total.total() / self.loss_samples as f64)
                .parse()
                .unwrap()
        })
    }
    fn p95(&self) -> Option<f64> {
        let rank = (self.values.len() * 95).div_ceil(100);
        (rank > 0).then(|| self.values[rank - 1])
    }
    fn status(&self, rows: &[Round], probed: bool) -> &'static str {
        let n = rows.len();
        if n == 0 {
            return "gap";
        }
        if rows[0].regional {
            return if self.critical {
                "rose"
            } else if self.warning || self.high > 0 {
                "amber"
            } else if !self.values.is_empty() || self.loss_samples > 0 {
                "mint"
            } else {
                "gap"
            };
        }
        if self.values.is_empty() {
            return if probed { "rose" } else { "gap" };
        }
        if (n == 1 && self.loss().unwrap_or(0.) >= 5.) || (n > 1 && self.lossy * 2 > n) {
            "rose"
        } else if self.lossy > 0 || self.high > 0 {
            "amber"
        } else {
            "mint"
        }
    }
}

fn bar(t: i64, rows: &[Round], threshold: Option<f64>, probed: bool, dial: bool) -> Value {
    let n = rows.len();
    if n == 0 {
        return if dial {
            json!({"t":t,"n":0,"status":"gap","p50":null,"p95":null,"loss":null,"lossSamples":0,"fails":0})
        } else {
            json!({"t":t,"n":0,"status":"gap"})
        };
    }
    let stats = Stats::new(rows, threshold, probed);
    let mut point = json!({"t":t,"n":n,"p50":median(&stats.values),"max":stats.values.last(),
        "loss":stats.loss(),"fails":n-stats.values.len(),"high":stats.high,"status":stats.status(rows,probed)});
    if dial {
        point["p95"] = json!(stats.p95());
        point["lossSamples"] = json!(stats.loss_samples);
    }
    point
}

pub(super) fn gap(kind: &str) -> i64 {
    if matches!(kind, "link" | "route" | "reference") {
        LATENCY_FRESH
    } else {
        7500
    }
}

struct Grid {
    start: i64,
    end: i64,
    count: usize,
    step: i64,
    dial: bool,
}

impl Grid {
    fn new(s: &Series, end: i64, rows: &[Round]) -> Self {
        let span = s.minutes * 60_000;
        let count = if let Some(step) = s.step_ms {
            (span / step) as usize
        } else {
            match (s.dial, s.minutes) {
                (_, 60) => 60,
                (false, 1440) => 48,
                (true, 1440) => 144,
                (true, 10080) => 1008,
                _ => 0,
            }
        };
        let step = if count > 0 {
            span / count as i64
        } else if rows.len() < 2 {
            if s.kind == "summary" {
                5000
            } else {
                30_000
            }
        } else {
            let mut gaps: Vec<_> = rows.windows(2).map(|w| w[1].at - w[0].at).collect();
            gaps.sort_unstable();
            gaps[gaps.len() / 2]
        };
        Self {
            start: end - span,
            end,
            count,
            step,
            dial: s.dial,
        }
    }

    /// A dial includes exact minute ticks in the preceding bucket. Detail
    /// bars include ticks at the left edge, except for the last sample.
    fn groups<'a>(
        &'a self,
        mut rows: &'a [Round],
    ) -> impl Iterator<Item = (i64, &'a [Round])> + 'a {
        (0..self.count).map(move |i| {
            let right = self.start + (i as i64 + 1) * self.step;
            let n = if i + 1 == self.count {
                rows.len()
            } else {
                rows.partition_point(|r| {
                    if self.dial {
                        r.at <= right
                    } else {
                        r.at < right
                    }
                })
            };
            let (group, rest) = rows.split_at(n);
            rows = rest;
            (right - self.step / 2, group)
        })
    }

    fn points(&self, kind: &str, rows: &[Round], threshold: Option<f64>) -> Vec<Value> {
        let probed = kind != "summary";
        let point = |t, group: &[Round]| bar(t, group, threshold, probed, self.dial);
        if self.count > 0 {
            return self
                .groups(rows)
                .map(|(t, group)| point(t, group))
                .collect();
        }
        rows.iter()
            .map(|r| point(r.at, std::slice::from_ref(r)))
            .collect()
    }

    fn segment_status(
        &self,
        db: &Connection,
        s: &Series,
        entry: &str,
        segments: &[Value],
        points: &mut [Value],
        baselines: &mut Baselines,
    ) -> Result<()> {
        let mut series = Vec::new();
        if let Some(carrier) = &s.carrier {
            if !carrier.starts_with(&format!("{entry}/")) {
                return Ok(());
            }
            series.push(("reference", Some(carrier.clone())));
        }
        if let Some(peer) = &s.peer {
            series.push(("peer", Some(peer.clone())));
        }
        for segment in segments {
            let key = segment["version"]
                .as_i64()
                .filter(|_| !segment["mode"].is_null())
                .map(|v| tasks::series_id(id(segment), v));
            series.push(("link", key));
        }
        let start = if self.count == 0 {
            self.start - LATENCY_FRESH
        } else {
            self.start
        };
        for (kind, key) in series {
            let mut rows = Vec::new();
            let mut threshold = None;
            if let Some(key) = key {
                rows = latency_rows(db, kind, &key, start, self.end, "$.latency", None)?;
                if !rows.is_empty() {
                    threshold = elevated_at(baselines.get(kind, &key, "$.latency")?);
                }
            }
            let mut groups = self.groups(&rows);
            for p in &mut *points {
                let group = if self.count > 0 {
                    groups.next().unwrap().1
                } else {
                    let t = p["t"].as_i64().unwrap();
                    let i = rows.partition_point(|r| r.at <= t);
                    if i > 0 && t - rows[i - 1].at <= LATENCY_FRESH {
                        &rows[i - 1..i]
                    } else {
                        &[]
                    }
                };
                if p["n"] == 0 {
                    continue;
                }
                let status = Stats::new(group, threshold, true).status(group, true);
                let rank = |s: &str| match s {
                    "rose" => 3,
                    "amber" => 2,
                    "gap" => 1,
                    _ => 0,
                };
                for field in ["segmentStatus", "status"] {
                    if rank(status) > rank(text(&p[field])) {
                        p[field] = json!(status);
                    }
                }
            }
        }
        Ok(())
    }
}

fn peer_estimates(
    db: &Connection,
    entry: Option<&str>,
    direct: bool,
    peer: &str,
    rows: &mut Vec<Round>,
    start: i64,
    end: i64,
) -> Result<()> {
    static PEER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^peer-(?:access\.[a-z][a-z0-9_-]*-)?[0-9a-f:.]+$").unwrap());
    if !entry
        .and_then(|e| peer.strip_suffix(&format!("-{e}")))
        .is_some_and(|prefix| PEER.is_match(prefix))
    {
        rows.clear();
        return Ok(());
    }
    let access = latency_rows(db, "peer", peer, start - FRESH, end, "$.latency", None)?;
    rows.retain_mut(|row| {
        let i = access.partition_point(|v| v.at <= row.at);
        if i == 0 || row.at - access[i - 1].at > FRESH {
            return false;
        }
        let ingress = access[i - 1].latency;
        row.latency = if direct {
            ingress
        } else {
            ingress.zip(row.latency).map(|(a, b)| a + b)
        };
        true
    });
    Ok(())
}

#[derive(Serialize)]
struct Bars<'a> {
    baseline: Option<f64>,
    end: i64,
    points: Points<'a>,
    start: i64,
    stats: Value,
    step: i64,
}

struct Points<'a> {
    grid: &'a Grid,
    kind: &'a str,
    samples: &'a [Value],
}

// Five-minute bars infer cadence from consecutive measurements. Two samples
// 1 ms apart imply up to 299,999 empty marks. Emit these directly into the
// response instead of allocating a JSON map for each missing round.
impl Serialize for Points<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if self.grid.count > 0 {
            return self.samples.serialize(serializer);
        }
        #[derive(Serialize)]
        struct Gap {
            n: u8,
            status: &'static str,
            t: i64,
        }
        let empty = |t| Gap {
            n: 0,
            status: "gap",
            t,
        };
        let mut seq = serializer.serialize_seq(None)?;
        let step = self.grid.step;
        let mut left = self.grid.start;
        for i in 0..=self.samples.len() {
            let next = self.samples.get(i);
            let right = next.map_or(self.grid.end, |p| p["t"].as_i64().unwrap());
            let delta = right - left;
            if delta > gap(self.kind) {
                if i == 0 {
                    for k in (1..=delta / step).rev() {
                        seq.serialize_element(&empty(right - step * k))?;
                    }
                } else if next.is_none() {
                    for k in 1..=delta / step {
                        seq.serialize_element(&empty(left + step * k))?;
                    }
                } else {
                    let intervals = ((delta as f64 / step as f64).round_ties_even() as i64).max(2);
                    for k in 1..intervals {
                        let t = (left as f64 + (delta * k) as f64 / intervals as f64)
                            .round_ties_even() as i64;
                        seq.serialize_element(&empty(t))?;
                    }
                }
            }
            if let Some(measured) = next {
                seq.serialize_element(measured)?;
            }
            left = right;
        }
        seq.end()
    }
}

pub(super) fn bars(
    db: &Connection,
    s: &Series,
    end: i64,
    windows: Option<&Windows>,
) -> Result<Vec<u8>> {
    let stored = s.stored(db)?;
    let start = end - s.minutes * 60_000;
    let summary = s.kind == "summary";
    let path = if summary {
        s.carrier
            .as_ref()
            .map_or_else(|| "$.segmentSum".into(), |c| format!("$.estimates.\"{c}\""))
    } else {
        "$.latency".into()
    };
    let day = windows
        .filter(|_| s.minutes == 1440 && matches!(s.kind.as_str(), "link" | "reference"))
        .map(|w| (w, s));
    let mut rows = latency_rows(db, &s.kind, &stored, start, end, &path, day)?;
    let (entry, segments) = if summary && !rows.is_empty() {
        tasks::history_segments(db, &config(db)?.1, &s.key, s.version)?
    } else {
        (None, Vec::new())
    };
    let mut baselines = Baselines::new(db, end, None);
    let baseline = if let Some(peer) = &s.peer {
        peer_estimates(
            db,
            entry.as_deref(),
            segments.is_empty(),
            peer,
            &mut rows,
            start,
            end,
        )?;
        None
    } else {
        baselines.get(&s.kind, &stored, &path)?
    };
    let grid = Grid::new(s, end, &rows);
    let mut points = grid.points(&s.kind, &rows, elevated_at(baseline));
    if let Some(entry) = entry {
        if !rows.is_empty() {
            grid.segment_status(db, s, &entry, &segments, &mut points, &mut baselines)?;
        }
    }
    let stats = Stats::new(&rows, None, !summary);
    let values = &stats.values;
    let mut summary_stats = json!({"n":rows.len(),"p50":median(values),"p95":stats.p95(),"max":values.last(),"loss":stats.loss()});
    if s.step_ms.is_some() {
        summary_stats["avg"] =
            json!((!values.is_empty())
                .then(|| values.iter().copied().sum::<super::Sum>().total() / values.len() as f64));
    }
    Ok(serde_json::to_vec(&Bars {
        baseline,
        end,
        points: Points {
            grid: &grid,
            kind: &s.kind,
            samples: &points,
        },
        start,
        stats: summary_stats,
        step: grid.step,
    })?)
}
