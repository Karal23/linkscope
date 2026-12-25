// Validate untrusted JSON at the boundary. Only the normalized fields below
// enter the topology, even when an editor sends a full config response back.
use crate::{check, Error, Result};
use chrono::{Datelike, NaiveDate};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};
use url::Url;

pub fn obj<'a>(v: &'a Value, label: &str) -> Result<&'a Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| Error::bad(format!("Invalid {label} format")))
}
pub fn items<'a>(v: &'a Value, label: &str, limit: usize) -> Result<&'a [Value]> {
    v.as_array()
        .filter(|xs| xs.len() <= limit)
        .map(Vec::as_slice)
        .ok_or_else(|| Error::bad(format!("Invalid {label} list")))
}
pub fn number(v: &Value, label: &str, high: f64) -> Result<()> {
    check(
        v.as_f64().is_some_and(|n| (0.0..=high).contains(&n)),
        400,
        format!("Invalid value for {label}"),
    )
}
pub fn word<'a>(v: &'a Value, label: &str, limit: usize) -> Result<&'a str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= limit)
        .ok_or_else(|| Error::bad(format!("Enter a valid {label}")))
}
pub fn or_word<'a>(v: &'a Value, default: &'a str, label: &str, limit: usize) -> Result<&'a str> {
    if v.is_null() || v == "" {
        Ok(default)
    } else {
        word(v, label, limit)
    }
}
pub fn choice<'a>(
    item: &'a Value,
    key: &str,
    default: &'a str,
    allowed: &[&str],
    label: &str,
) -> Result<&'a str> {
    let value = item.get(key).map_or(Some(default), Value::as_str);
    value
        .filter(|v| allowed.contains(v))
        .ok_or_else(|| Error::bad(format!("Invalid {label} option")))
}
pub fn valid_id(key: &str, limit: usize) -> bool {
    key.len() <= limit
        && key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Keep the address used in existing peer history IDs and route bindings.
/// Python ipaddress encodes the mapped IPv4 portion as two hex groups.
pub fn ip_text(ip: IpAddr) -> String {
    if let IpAddr::V6(v6) = ip {
        if v6.to_ipv4_mapped().is_some() {
            let segments = v6.segments();
            return format!("::ffff:{:x}:{:x}", segments[6], segments[7]);
        }
    }
    ip.to_string()
}

pub fn host_address(s: &str) -> Result<String> {
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(ip_text(ip));
    }
    check(
        s.trim_end_matches('.').split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }),
        400,
        "Enter one IP address or hostname",
    )?;
    Ok(s.to_ascii_lowercase())
}

fn test_address(v: &Value, proxy: bool) -> Result<Option<&str>> {
    if v.is_null() || v == "" {
        return Ok(None);
    }
    let s = word(v, if proxy { "test proxy" } else { "HTTP 204 URL" }, 1024)?;
    let u = Url::parse(s).map_err(|_| Error::bad("Invalid test URL"))?;
    // Check the original authority and proxy path before URL normalization
    // turns escaped hostnames and dot segments into valid-looking endpoints.
    let rest = s.split_once("://").map_or("", |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    check(
        !authority.is_empty()
            && authority.is_ascii()
            && !authority.contains(['@', '%'])
            && (u.scheme() == "http" || (!proxy && u.scheme() == "https"))
            && u.has_host()
            && u.fragment().is_none()
            && u.port() != Some(0)
            && (!proxy || rest.strip_suffix('/').unwrap_or(rest) == authority)
            && !s
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '\\'),
        400,
        "Enter a valid HTTP proxy or HTTP(S) 204 test URL",
    )?;
    if let Some(url::Host::Domain(domain)) = u.host() {
        host_address(domain)?;
    }
    Ok(Some(if proxy { s.trim_end_matches('/') } else { s }))
}

fn node(item: &Value) -> Result<Value> {
    let kind = choice(
        item,
        "kind",
        "",
        &["agent", "ingress", "ping", "shared"],
        "node type",
    )?;
    let cc = &item["countryCode"];
    check(
        cc.is_null()
            || cc == ""
            || cc
                .as_str()
                .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic())),
        400,
        "Enter a two-letter country or region code",
    )?;
    let source = if kind == "agent" {
        Some(choice(
            item,
            "source",
            "system",
            &["system", "simulated"],
            "report source",
        )?)
    } else {
        None
    };
    let direction = choice(
        item,
        "direction",
        "both",
        &["up", "down", "both", "max", "single"],
        "billing direction",
    )?;
    check(
        direction != "single" || kind == "shared",
        400,
        "Invalid billing direction option",
    )?;
    for (k, max, msg) in [
        ("resetDay", 31, "Choose a monthly reset day from 1 to 31"),
        ("port", 65535, "Enter a TCP port from 1 to 65535"),
    ] {
        check(
            item[k].is_null() || item[k].as_i64().is_some_and(|i| (1..=max).contains(&i)),
            400,
            msg,
        )?;
    }
    let address = &item["address"];
    let address = if address.is_null() || address == "" {
        None
    } else {
        Some(host_address(word(address, "probe address", 253)?)?)
    };
    let mut v = json!({
        "kind":kind,"countryCode":cc.as_str().unwrap_or("").to_ascii_uppercase(),
        "icon":choice(item,"icon","server",&["globe","server","router","relay","home"],"icon")?,
        "place":or_word(&item["place"],"Unknown","region",60)?,
        "provider":or_word(&item["provider"],"Unknown","provider",64)?,
        "role":or_word(&item["role"],"Node","role",40)?,
        "source":source,"direction":direction,"resetDay":item["resetDay"],"port":item["port"],"address":address,
    });
    let expires = &item["expiresOn"];
    if !expires.is_null() && expires != "" {
        check(
            expires.as_str().is_some_and(|s| {
                s.len() == 10
                    && s.parse::<NaiveDate>()
                        .is_ok_and(|d| d.year() > 0 && d.to_string() == s)
            }),
            400,
            "Enter a valid expiry date (YYYY-MM-DD)",
        )?;
        v["expiresOn"] = expires.clone();
    }
    let months = &item["billingMonths"];
    if !months.is_null() && months != "" {
        check(
            months.as_i64().is_some_and(|i| (1..=119988).contains(&i)),
            400,
            "Enter a valid term in whole months",
        )?;
        v["billingMonths"] = months.clone();
    }
    for k in ["quotaGiB", "usedGiB"] {
        if !item[k].is_null() {
            number(&item[k], k, 1e8)?;
        }
        v[k] = item[k].clone();
    }
    if let Some(unlimited) = item.get("unlimited") {
        check(
            unlimited.is_boolean(),
            400,
            "Invalid unlimited traffic setting",
        )?;
        if unlimited == true {
            check(
                v["quotaGiB"].is_null(),
                400,
                "An unlimited node cannot have a traffic cap",
            )?;
            v["unlimited"] = json!(true);
        }
    }
    Ok(v)
}

fn link(item: &Value, name: &str, nodes: &HashMap<String, Value>) -> Result<Value> {
    let (a, b, mode, observer) = (&item["from"], &item["to"], &item["mode"], &item["observer"]);
    let known = |v: &Value| v.as_str().is_some_and(|k| nodes.contains_key(k));
    check(
        a != b && known(a) && known(b),
        400,
        format!("Select two different nodes for the link “{name}”"),
    )?;
    check(
        mode.is_null() || mode == "ICMP" || mode == "TCP",
        400,
        "Invalid measurement method option",
    )?;
    if !mode.is_null() {
        check(
            (observer == a || observer == b)
                && nodes[observer.as_str().unwrap()]["kind"] == "agent",
            400,
            format!("Select a host probe at one end of the link “{name}”"),
        )?;
    }
    check(
        item.get("standalone").is_none_or(Value::is_boolean),
        400,
        "Invalid standalone measurement setting",
    )?;
    Ok(
        json!({"standalone":item["standalone"],"from":a,"to":b,"mode":mode,
        "observer":(!mode.is_null()).then_some(observer),
        "service":or_word(&item["service"],"Connection","link type",64)?}),
    )
}

fn route(
    item: &Value,
    name: &str,
    nodes: &HashMap<String, Value>,
    links: &HashMap<String, Value>,
) -> Result<Value> {
    let entry = item["entry"]
        .as_str()
        .filter(|k| nodes.contains_key(*k))
        .ok_or_else(|| Error::bad(format!("The entry node for “{name}” does not exist")))?;
    let mut current = entry;
    let mut seen = HashSet::from([entry]);
    for lid in items(&item["tail"], "route segment", 64)? {
        let next = lid
            .as_str()
            .and_then(|k| links.get(k))
            .filter(|l| l["from"] == current)
            .and_then(|l| l["to"].as_str());
        current = next.filter(|k| seen.insert(k)).ok_or_else(|| {
            Error::bad(format!(
                "Connect the links in “{name}” in order without repeating a node"
            ))
        })?;
    }
    check(
        item.get("test").is_none_or(Value::is_boolean),
        400,
        "Invalid end-to-end test setting",
    )?;
    let mode = choice(
        item,
        "testMode",
        "http204",
        &["http204", "tls"],
        "end-to-end test method",
    )?;
    let url = test_address(&item["testUrl"], false)?;
    check(
        mode != "tls" || url.is_none_or(|s| s.to_ascii_lowercase().starts_with("https://")),
        400,
        "A TLS handshake requires an HTTPS URL",
    )?;
    Ok(
        json!({"entry":entry,"tail":item["tail"],"test":item["test"]==true,
        "testSource":choice(item,"testSource","system",&["system","simulated"],"test source")?,
        "testMode":mode,"testProxy":test_address(&item["testProxy"],true)?,"testUrl":url}),
    )
}

pub fn topology(raw: &Value) -> Result<Value> {
    obj(raw, "topology")?;
    let mut cfg = json!({});
    let mut nodes = HashMap::new();
    let mut links = HashMap::new();
    let mut referenced = HashSet::new();
    for group in ["nodes", "links", "routes"] {
        let mut ids = HashSet::new();
        let mut rows = vec![];
        for item in items(&raw[group], group, 256)? {
            obj(item, group)?;
            let key = item["id"].as_str().unwrap_or_default();
            check(valid_id(key,40) && !key.starts_with("peer-") && !matches!(key,"all"|"client"),400,
                  "Start the ID with a lowercase letter. Use lowercase letters, digits, hyphens or underscores.")?;
            check(ids.insert(key), 400, format!("Duplicate ID {key}"))?;
            let name = word(&item["name"], "name", 64)?;
            let tone = choice(
                item,
                "tone",
                "mint",
                &["mint", "blue", "violet", "rose", "neutral"],
                "color",
            )?;
            let mut v = match group {
                "nodes" => node(item)?,
                "links" => link(item, name, &nodes)?,
                _ => route(item, name, &nodes, &links)?,
            };
            v["name"] = json!(name);
            v["tone"] = json!(tone);
            v["id"] = json!(key);
            match group {
                "nodes" => {
                    nodes.insert(key.to_owned(), v.clone());
                }
                "links" => {
                    links.insert(key.to_owned(), v.clone());
                }
                _ => {
                    for k in item["tail"].as_array().unwrap() {
                        referenced.insert(k.as_str().unwrap());
                    }
                }
            }
            rows.push(v);
        }
        cfg[group] = Value::Array(rows);
    }
    for l in cfg["links"].as_array_mut().unwrap() {
        if l["standalone"].is_null() {
            l["standalone"] = json!(!referenced.contains(l["id"].as_str().unwrap()));
        }
    }
    Ok(cfg)
}
