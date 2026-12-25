use super::{
    by_id, complete_sum, id, list, text,
    timing::{loss_alerts, Round},
    Readings, LATENCY_FRESH,
};
use crate::store::{now_ms, peer_id, DAY};
use crate::Result;
use hmac::{Hmac, Mac};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::{collections::HashMap, sync::LazyLock};

fn pseudonym(raw: &str, secret: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(raw.as_bytes());
    format!("peer-{}", hex::encode(&mac.finalize().into_bytes()[..16]))
}

/// Only resolve a visible pseudonym. A viewer cannot supply a raw address.
pub(super) fn resolve(db: &Connection, key: &str, secret: &[u8]) -> Result<Option<String>> {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(peer-[a-f0-9]{32})-([a-z][a-z0-9_-]{0,39})$").unwrap());
    let Some(m) = PATTERN.captures(key) else {
        return Ok(None);
    };
    let mut stmt = db.prepare("SELECT id,body FROM latest WHERE kind='access' AND at>?")?;
    let mut rows = stmt.query([now_ms() - DAY])?;
    while let Some(row) = rows.next()? {
        let (reporter, access) = (row.get::<_, String>(0)?, row.get::<_, Value>(1)?);
        for s in list(&access["sessions"]) {
            if s["entry"] != m[2] {
                continue;
            }
            let raw = peer_id(text(&s["ip"]), &reporter);
            if pseudonym(&raw, secret) == m[1] {
                return Ok(Some(format!("{}-{}", raw, &m[2])));
            }
        }
    }
    Ok(None)
}

pub(super) struct Session {
    at: i64,
    raw: String,
    source: Value,
    pub sample: Value,
    pub traffic: Map<String, Value>,
}

#[derive(Default)]
pub(super) struct Sessions {
    index: HashMap<(String, String), usize>,
    pub items: Vec<Session>,
}

impl Sessions {
    pub fn add(&mut self, reporter: &str, at: i64, access: &Value, routes: &HashMap<&str, &Value>) {
        for s in list(&access["sessions"]) {
            let entry = text(&s["entry"]);
            let mut traffic = Map::new();
            for (key, v) in s["traffic"].as_object().unwrap() {
                if let Some(r) = routes.get(key.as_str()) {
                    if r["entry"] == entry
                        && access["routeVersions"][key] == r["version"]
                        && r["testSource"] == access["source"]
                    {
                        traffic.insert(key.clone(), v.clone());
                    }
                }
            }
            if traffic.is_empty() {
                continue;
            }
            let raw = peer_id(text(&s["ip"]), reporter);
            let pair = (raw.clone(), entry.to_owned());
            let source = access["source"].clone();
            if let Some(&i) = self.index.get(&pair) {
                let item = &mut self.items[i];
                item.at = at;
                item.sample = s.clone();
                item.source = source;
                item.traffic.extend(traffic);
            } else {
                self.index.insert(pair, self.items.len());
                self.items.push(Session {
                    at,
                    raw,
                    source,
                    sample: s.clone(),
                    traffic,
                });
            }
        }
    }
}

pub(super) fn reported(
    readings: &Readings,
    routes: &[Value],
    nodes: &[Value],
    viewer_key: Option<&[u8]>,
    lanes: Vec<Value>,
) -> (Vec<Value>, Vec<Value>) {
    let nodes = by_id(nodes);
    let routes = by_id(routes);
    let mut indices = HashMap::new();
    let mut sources = Vec::new();
    let mut links = Vec::new();
    for (item, via) in readings.sessions.iter().zip(lanes) {
        let Session {
            raw,
            at,
            source,
            sample: s,
            traffic,
        } = item;
        let entry = text(&s["entry"]);
        let tone = &nodes[entry]["tone"];
        let ip = if viewer_key.is_some() {
            "Address hidden"
        } else {
            text(&s["ip"])
        };
        let i = *indices.entry(raw).or_insert_with(|| {
            let source_id = viewer_key.map_or_else(|| raw.clone(), |k| pseudonym(raw, k));
            sources.push(
                json!({"id":source_id,"kind":"peer","name":s["place"],"place":s["place"],
                "provider":s["provider"],"sourceIp":ip,"source":source,"last":at,"entries":[],
                "role":"Access source","col":0,"icon":"globe","tone":tone,"state":"connected"}),
            );
            sources.len() - 1
        });
        sources[i]["entries"]
            .as_array_mut()
            .unwrap()
            .push(json!(entry));
        let source_id = id(&sources[i]);
        let series = format!("{raw}-{entry}");
        let mut reading = json!({"latency":s["latency"],"packetLoss":s["packetLoss"],"failureRate":s["failureRate"]});
        if s["mode"] == "TCP" {
            reading["tcpTimeout"] = s["tcpTimeout"].clone();
            reading["tcpLoss"] = json!(readings.rate("peer", &series));
        }
        for k in ["forward", "reverse"] {
            reading[k] = json!(complete_sum(traffic.values().map(|v| v[k].as_f64())));
        }
        let direct = traffic
            .keys()
            .any(|k| list(&routes[k.as_str()]["tail"]).is_empty());
        links.push(
            json!({"id":format!("{source_id}-{entry}"),"from":source_id,"to":entry,
            "observer":source_id,"sourceIp":ip,"source":source,"mode":s["mode"],"direct":direct,
            "traffic":traffic,"tone":tone,"last":at,"reading":reading,"service":s["provider"],
            "name":if direct {"Direct connection"}else{"Access link"},"via":via,"_peer":series}),
        );
    }
    let row = |e: &Value| nodes[text(e)]["row"].as_f64().unwrap_or(0.5);
    let centre = |n: &Value| {
        let entries = list(&n["entries"]);
        entries.iter().map(row).sum::<super::Sum>().total() / entries.len() as f64
    };
    sources.sort_by(|a, b| centre(a).total_cmp(&centre(b)));
    let len = sources.len();
    for (i, n) in sources.iter_mut().enumerate() {
        n["row"] = json!(match len {
            1 => row(&n["entries"][0]),
            2 => 0.19 + 0.62 * i as f64,
            _ => 0.06 + 0.88 * i as f64 / (len - 1) as f64,
        });
    }
    (sources, links)
}

pub(super) fn fixed(
    db: &Connection,
    carriers: &Value,
    nodes: &mut [Value],
    routes: &[Value],
    readings: &Readings,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut sources = Vec::new();
    let mut links = Vec::new();
    for (carrier, def) in carriers.as_object().unwrap() {
        let source_id = format!("peer-fixed-{carrier}");
        let source_name = format!("{} {}", text(&def["region"]), text(&def["provider"]));
        sources.push(json!({"id":source_id,"name":source_name,"place":def["region"],"provider":def["provider"],
            "countryCode":"CN","kind":"reference","role":"Fixed entry","icon":"globe","tone":"rose","state":"reference","routed":true}));
        for node in nodes.iter_mut().filter(|n| n["routed"] == true) {
            let entry = id(node);
            let series = format!("{entry}/{carrier}-icmp");
            let (stamp, sample) = readings.get("reference", &series);
            let fresh = stamp.is_some_and(|t| readings.now - t <= LATENCY_FRESH);
            let loss = sample["packetLoss"].as_f64().filter(|_| fresh);
            let mut alert = None;
            if let (Some(at), Some(loss)) = (stamp, loss) {
                let mut rounds = [Round::new(at, None, Some(loss))];
                loss_alerts(db, &series, &mut rounds)?;
                alert = rounds[0].alert;
            }
            let reading = json!({"id":series,"region":def["region"],"provider":def["provider"],"mode":"ICMP",
                "at":stamp,"latency":fresh.then_some(&sample["latency"]),"packetLoss":loss,"lossAlert":alert,
                "loss":if fresh {readings.rate("reference",&series)}else{None}});
            let candidates: Vec<_> = routes
                .iter()
                .filter(|r| r["entry"] == entry)
                .map(id)
                .collect();
            links.push(json!({"id":format!("{source_id}-{entry}"),"from":source_id,"to":entry,"observer":entry,
                "referenceId":series,"mode":"ICMP","tone":"rose","service":"Fixed entry probe",
                "name":format!("{} → {source_name}",text(&node["name"])),"last":stamp,"pending":stamp.is_none(),
                "reading":reading,"traffic":{},"candidates":candidates}));
            node.as_object_mut()
                .unwrap()
                .entry("references")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(reading);
        }
    }
    Ok((sources, links))
}
