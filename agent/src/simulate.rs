//! Development preview only. All samples pass through the authenticated panel API.
use crate::{
    control::Panel,
    measure::task_result,
    schedule::{MEASURE, POLL},
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn uniform(low: f64, high: f64) -> f64 {
    low + fastrand::f64() * (high - low)
}

fn tenth(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn segments(plan: &Value, tick: u64) -> Result<Value> {
    let mut links = json!({});
    for (id, task) in plan["links"].as_object().context("missing links")? {
        let base = match id.as_str() {
            "gz-hk" => 23.0,
            "sh-hk" => 29.0,
            "hk-hk" => 3.0,
            "hk-jp" => 44.0,
            "la-sjc" => 10.0,
            _ => 20.0,
        };
        let bad = id == "gz-hk" && tick % 24 < 9;
        let delay = base * uniform(0.94, 1.09) + if bad { 7.0 } else { 0.0 };
        let metric = if task["mode"] == "ICMP" {
            "packetLoss"
        } else {
            "failureRate"
        };
        links[id] = task_result(
            task,
            json!({
                "latency": tenth(delay),
                "forward": tenth(uniform(6.0, 19.0)), "reverse": tenth(uniform(15.0, 34.0)),
                (metric): if bad { tenth(uniform(1.0, 3.0)) } else { 0.0 }
            }),
        );
    }
    Ok(links)
}

fn client(panel: &mut Panel, cfg: &Value, tick: u64, measure: bool) -> Result<()> {
    let plan = panel.tasks(None)?;
    let profiles = plan["profiles"].as_object().context("missing profiles")?;
    if profiles.is_empty() {
        return Ok(());
    }

    let mut routes = json!({});
    let mut versions = json!({});
    let mut sessions = BTreeMap::new();
    // Profiles are sorted by ID in JSON. The preview outage targets only
    // the first configured route, as in the original demo.
    let first = cfg["routes"]
        .as_array()
        .context("missing routes")?
        .iter()
        .filter_map(|route| route["id"].as_str())
        .find(|id| profiles.contains_key(*id));
    for (rid, profile) in profiles {
        versions[rid] = profile["version"].clone();
        if let Some(task) = plan["routes"].get(rid).filter(|_| measure) {
            let base = match rid.as_str() {
                "hk-main" => 47.0,
                "hk-backup" => 51.0,
                "us-main" => 195.0,
                "us-direct" => 160.0,
                "jp-main" => 95.0,
                _ => 60.0,
            };
            let result = if tick % 53 == 17 && first == Some(rid.as_str()) {
                json!({"status":"timeout"})
            } else {
                json!({"status":"ok", "latency":tenth(base * uniform(0.94,1.06))})
            };
            routes[rid] = task_result(task, result);
        }

        let entry = profile["entry"].as_str().context("missing entry")?;
        let (ip, place, provider) = if rid == "hk-backup" && tick / 18 % 2 == 1 {
            ("203.0.113.71", "Chengdu", "China Mobile")
        } else if entry == "gz" && rid != "hk-backup" {
            ("192.0.2.18", "Hangzhou", "China Telecom")
        } else {
            ("2001:db8:32::54", "Nanjing", "China Telecom")
        };
        let session = sessions.entry((ip, entry)).or_insert_with(|| {
            let ping = profile["direct"] == true
                && cfg["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["id"] == entry && n["kind"] == "ping");
            let latency = if profile["direct"] == true {
                uniform(147.0, 160.0)
            } else {
                uniform(5.0, 12.0)
            };
            json!({
                "ip": ip, "place": place, "provider": provider, "entry":entry,
                "mode": if ping {"ICMP"} else {"TCP"}, "latency":tenth(latency),
                (if ping {"packetLoss"} else {"failureRate"}):0, "traffic":{}
            })
        });
        session["traffic"][rid] =
            json!({"forward":tenth(uniform(3.0,8.0)), "reverse":tenth(uniform(8.0,17.0))});
    }
    panel.send(
        json!({"sessions":sessions.into_values().collect::<Vec<_>>(),
                     "routes":routes, "routeVersions":versions}),
        None,
    )?;
    Ok(())
}

struct Preview {
    boot: u64,
    tick: u64,
    counters: HashMap<String, (u64, u64)>,
}

impl Preview {
    fn host(&mut self, key: &str) -> Value {
        let scale = (key.bytes().map(u64::from).sum::<u64>() % 6 + 1) as f64;
        let up = (scale * uniform(5.0, 10.0) * 100.0).round() / 100.0;
        let down = (scale * uniform(8.0, 15.0) * 100.0).round() / 100.0;
        let (tx, rx) = self
            .counters
            .entry(key.to_owned())
            .or_insert((500 << 20, 650 << 20));
        *tx += (up * POLL.as_secs_f64() * 1e6 / 8.0).round() as u64;
        *rx += (down * POLL.as_secs_f64() * 1e6 / 8.0).round() as u64;
        let ram = uniform(38.0, 64.0);
        json!({
            "cpu": (uniform(12.0,59.0)*100.0).round()/100.0, "ram": ram, "ramUsed": 8.0*ram/100.0,
            "memoryGiB":8, "disk":44, "diskUsed":44, "diskGiB":100,
            "up":up, "down":down, "txBytes":tx, "rxBytes":rx,
            "procs":85 + 23 * scale as i32 + fastrand::i32(-2..=2),
            "tcp":12 + 9 * scale as i32 + fastrand::i32(-4..=4),
            "udp":4 + scale as i32 + fastrand::i32(-1..=1),
            "nic":"eth0", "boot":self.boot, "os":"Debian 12", "kernel":"6.1.0-31-amd64",
            "processor":"Virtual CPU", "arch":"x86_64", "virt":"kvm", "cores":4, "version":"local-reporter/1"
        })
    }

    fn send(&mut self, panel: &mut Panel, tokens: &Path, measure: bool) -> Result<()> {
        self.tick += 1;
        let cfg = panel.config()?;
        for node in cfg["nodes"].as_array().context("missing nodes")? {
            if node["kind"] != "agent" || node["source"] != "simulated" {
                continue;
            }
            let key = node["id"].as_str().context("missing node ID")?;
            if key == "tpe" && (3..31).contains(&(self.tick % 36)) {
                continue;
            }
            panel.simulate_as(tokens, key)?;
            let mut data = json!({"host": self.host(key)});
            if measure {
                data["links"] = segments(&panel.tasks(None)?, self.tick)?;
            }
            panel.send(data, None)?;
        }
        panel.simulate_as(tokens, "client")?;
        client(panel, &cfg, self.tick, measure)
    }
}

pub fn run(url: &str, tokens: &Path, once: bool) -> Result<()> {
    let mut panel = Panel::preview(url, tokens)?;
    let mut preview = Preview {
        boot: (SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() - 40 * 86400) * 1000,
        tick: 0,
        counters: HashMap::new(),
    };
    let mut next = Instant::now();
    loop {
        let start = Instant::now();
        let measure = start >= next;
        let result = preview.send(&mut panel, tokens, measure);
        if once {
            return result;
        }
        if measure {
            next = start + MEASURE;
        }
        if let Err(error) = result {
            eprintln!("模拟上报未完成 {error}");
        }
        thread::sleep(
            POLL.saturating_sub(start.elapsed())
                .max(Duration::from_millis(100)),
        );
    }
}
