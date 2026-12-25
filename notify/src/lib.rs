//! Persistent incident detection and outbound-only notification delivery.
mod engine;
mod queue;
pub mod telegram;
pub use engine::billing_period;

use chrono::Utc;
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DAY: i64 = 86_400_000;

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn new(status: u16, message: &str) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::new(500, "Notification database unavailable")
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::new(500, "Notification settings unavailable")
    }
}

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::new(500, "Invalid notification data")
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap_or_default()
}

pub fn write_private(path: &Path, value: &Value) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    serde_json::to_writer(&mut file, value)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn defaults() -> Value {
    json!({
        "revision": 0, "token": "", "enabled": false, "chatId": "", "topicId": null, "muteUntil": 0,
        "host": true, "link": true, "latency": true, "missing": true, "quota": true,
        "offlineSeconds": 60, "failureRounds": 3, "recoveryRounds": 3,
        "latencySeconds": 180, "missingSeconds": 90, "mutedLinks": []
    })
}

fn valid_link(key: &str) -> bool {
    key.len() <= 80
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

fn valid_chat(chat: &str) -> bool {
    let digits = chat.strip_prefix('-').unwrap_or(chat);
    chat.is_empty()
        || ((5..=20).contains(&digits.len())
            && !digits.starts_with('0')
            && digits.bytes().all(|c| c.is_ascii_digit()))
}

fn validate(cfg: &mut Value) -> Result<()> {
    let muted = list(&cfg["mutedLinks"]);
    if !cfg["mutedLinks"].is_array()
        || muted.len() > 64
        || !muted.iter().all(|k| valid_link(text(k)))
    {
        return Err(Error::new(400, "Select up to 64 valid links to mute"));
    }
    cfg["mutedLinks"] = json!(muted.iter().map(text).collect::<BTreeSet<_>>());
    for key in ["enabled", "host", "link", "latency", "missing", "quota"] {
        if !cfg[key].is_boolean() {
            return Err(Error::new(400, "Invalid notification setting"));
        }
    }
    for (key, low, high) in [
        ("offlineSeconds", 30, 600),
        ("failureRounds", 2, 10),
        ("recoveryRounds", 2, 10),
        ("latencySeconds", 60, 1800),
        ("missingSeconds", 60, 900),
    ] {
        if !(low..=high).contains(&number(&cfg[key])) {
            return Err(Error::new(400, "Notification threshold out of range"));
        }
    }
    if !cfg["chatId"].as_str().is_some_and(valid_chat) {
        return Err(Error::new(
            400,
            "Use a numeric chat ID. Group IDs may be negative.",
        ));
    }
    if !cfg["topicId"].is_null() && !(1..=i64::from(i32::MAX)).contains(&number(&cfg["topicId"])) {
        return Err(Error::new(400, "Invalid topic ID"));
    }
    if !cfg["muteUntil"]
        .as_i64()
        .is_some_and(|t| (0..=now_ms() + 7 * DAY).contains(&t))
    {
        return Err(Error::new(400, "Mute notifications for up to seven days"));
    }
    if cfg["token"] != "" && !telegram::valid_token(text(&cfg["token"])) {
        return Err(Error::new(400, "Invalid bot token"));
    }
    if cfg["enabled"] == true && (cfg["token"] == "" || cfg["chatId"] == "") {
        return Err(Error::new(400, "Enter a bot token and chat ID first"));
    }
    Ok(())
}

// Python used json.dumps with a space after each comma. All three fields are
// restricted to ASCII, so existing queue entries retain the same destination.
fn destination(cfg: &Value) -> String {
    let value = format!("[{}, {}, {}]", cfg["token"], cfg["chatId"], cfg["topicId"]);
    format!("{:x}", Sha256::digest(value))
}

fn enabled(cfg: &Value, now: i64) -> bool {
    cfg["enabled"] == true && number(&cfg["muteUntil"]) <= now
}

fn muted_incidents(cfg: &Value) -> HashSet<String> {
    list(&cfg["mutedLinks"])
        .iter()
        .flat_map(|link| {
            ["link", "latency", "missing"].map(|kind| format!("{kind}:{}", text(link)))
        })
        .collect()
}

fn public(mut value: Value) -> Value {
    let token = value.as_object_mut().unwrap().remove("token");
    value["hasToken"] = json!(token.is_some_and(|v| v != ""));
    value
}

pub struct Settings {
    path: PathBuf,
    value: Mutex<Value>,
}

impl Settings {
    pub fn new(state: &Path) -> Result<Self> {
        let path = state.join("notifications.json");
        let mut value = defaults();
        if path.try_exists()? {
            let saved: serde_json::Map<String, Value> = serde_json::from_slice(&fs::read(&path)?)?;
            value.as_object_mut().unwrap().extend(saved);
        }
        Ok(Self {
            path,
            value: Mutex::new(value),
        })
    }

    fn read(&self) -> Value {
        self.value.lock().unwrap().clone()
    }

    pub fn save(&self, raw: &Value) -> Result<Value> {
        if !raw.is_object() {
            return Err(Error::new(400, "Invalid notification settings format"));
        }
        let mut old = self.value.lock().unwrap();
        if !raw["revision"].is_i64() || raw["revision"] != old["revision"] {
            return Err(Error::new(
                409,
                "Notification settings changed elsewhere. Reload before saving.",
            ));
        }
        let mut cfg = defaults();
        for (key, value) in cfg.as_object_mut().unwrap() {
            *value = raw.get(key).unwrap_or(&old[key]).clone();
        }
        if cfg["token"] == "" || cfg["token"].is_null() {
            cfg["token"] = old["token"].clone();
        }
        validate(&mut cfg)?;
        cfg["revision"] = json!(number(&old["revision"]) + 1);
        write_private(&self.path, &cfg)?;
        *old = cfg.clone();
        Ok(public(cfg))
    }

    pub fn status(&self, db: &Connection, fixed: &Value) -> Result<Value> {
        let mut active = Vec::new();
        let mut states = db.prepare("SELECT body FROM notification_state")?;
        for body in states.query_map([], |row| row.get::<_, Value>(0))? {
            let state = body?;
            if number(&state["level"]) > 0 {
                let mut item = json!({});
                for k in ["title", "detail", "since", "level", "suppressed", "muted"] {
                    item[k] = state[k].clone();
                }
                active.push(item);
            }
        }
        active.sort_by_key(|s| std::cmp::Reverse(number(&s["since"])));
        let mut jobs = db.prepare(
            "SELECT id,title,phase,status,attempts,created,sent,error FROM notification_jobs ORDER BY id DESC LIMIT 30"
        )?;
        let deliveries = jobs
            .query_map([], |row| {
                Ok(json!({
                    "id": row.get::<_,i64>(0)?, "title": row.get::<_,String>(1)?,
                    "phase": row.get::<_,String>(2)?, "status": row.get::<_,String>(3)?,
                    "attempts": row.get::<_,i64>(4)?, "created": row.get::<_,i64>(5)?,
                    "sent": row.get::<_,Option<i64>>(6)?, "error": row.get::<_,Option<String>>(7)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let cfg: Value =
            db.query_row("SELECT body FROM config WHERE id=1", [], |row| row.get(0))?;
        Ok(json!({
            "settings": public(self.read()), "active": active,
            "deliveries": deliveries, "linkTargets": link_targets(&cfg, fixed)
        }))
    }
}

fn link_targets(cfg: &Value, fixed: &Value) -> Vec<Value> {
    let nodes = list(&cfg["nodes"]);
    let names: HashMap<_, _> = nodes
        .iter()
        .map(|n| (text(&n["id"]), text(&n["name"])))
        .collect();
    let routes = list(&cfg["routes"]);
    let mut targets = vec![];
    for link in list(&cfg["links"]) {
        if link["standalone"] == true
            || routes
                .iter()
                .any(|r| list(&r["tail"]).contains(&link["id"]))
        {
            let name = format!(
                "{} → {}",
                names[text(&link["from"])],
                names[text(&link["to"])]
            );
            targets.push(json!({"id":link["id"], "name":name}));
        }
    }
    for n in nodes {
        if n["kind"] == "agent" && routes.iter().any(|r| r["entry"] == n["id"]) {
            for (carrier, target) in fixed.as_object().into_iter().flatten() {
                let id = format!("peer-fixed-{carrier}-{}", text(&n["id"]));
                let name = format!(
                    "{} → {} {}",
                    text(&n["name"]),
                    text(&target["region"]),
                    text(&target["provider"])
                );
                targets.push(json!({"id":id,"name":name}));
            }
        }
    }
    targets
}
