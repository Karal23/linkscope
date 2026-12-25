//! Standalone HTTPS monitor. Needs only a dashboard origin and Telegram credentials.
use clap::Parser;
use curl::easy::{Easy, List};
use linkscope_notify::{telegram, write_private};
use serde_json::{json, Value};
use std::error::Error;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    state: PathBuf,
    /// Send one test notification and exit
    #[arg(long)]
    test: bool,
}

const INVALID: &str = "Invalid dashboard response";
const UNREACHABLE: &str = "Cannot reach the dashboard or read probe data";

fn validate_config(cfg: &mut Value) -> Result<(), &'static str> {
    let raw = cfg["origin"].as_str().unwrap_or_default();
    let origin = Url::parse(raw).map_err(|_| "Use an HTTPS dashboard origin")?;
    if origin.scheme() != "https"
        || !origin.has_host()
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || raw
            .split_once("://")
            .is_none_or(|(_, authority)| authority.trim_end_matches('/').contains(['/', '\\']))
    {
        return Err("Use an HTTPS dashboard origin");
    }
    cfg["origin"] = json!(raw.trim_end_matches('/'));
    if !telegram::valid_token(cfg["token"].as_str().unwrap_or_default())
        || !(cfg["chatId"].as_str().is_some_and(|id| !id.is_empty())
            || cfg["chatId"].as_i64().is_some_and(|id| id != 0))
    {
        return Err("Valid bot settings required");
    }
    Ok(())
}

fn health_problem(data: &Value, now: i64) -> Option<&'static str> {
    let (Some(agents), Some(stamp)) = (data["agents"].as_u64(), data["now"].as_i64()) else {
        return Some(INVALID);
    };
    if now.abs_diff(stamp) > 120_000 {
        return Some("The dashboard timestamp is out of sync");
    }
    if agents > 0
        && data["lastReport"]
            .as_i64()
            .is_none_or(|t| now.abs_diff(t) > 120_000)
    {
        return Some("No new probe data for over two minutes");
    }
    None
}

fn fetch_panel(origin: &str) -> Result<Value, Box<dyn Error>> {
    let mut easy = Easy::new();
    easy.url(&format!("{origin}/api/v1/health"))?;
    #[cfg(test)]
    easy.noproxy("127.0.0.1")?;
    easy.timeout(Duration::from_secs(10))?;
    easy.useragent("Linkscope-Watchdog/1")?;
    let mut headers = List::new();
    headers.append("Accept: application/json")?;
    easy.http_headers(headers)?;
    let mut raw = Vec::new();
    {
        let mut transfer = easy.transfer();
        transfer.write_function(|data| {
            raw.extend_from_slice(&data[..data.len().min(4097 - raw.len())]);
            Ok(data.len())
        })?;
        transfer.perform()?;
    }
    if easy.response_code()? != 200 {
        return Err(UNREACHABLE.into());
    }
    if raw.len() > 4096 {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&raw)?)
}

struct Monitor {
    path: PathBuf,
    state: Value,
}

impl Monitor {
    fn new(path: &Path) -> Result<Self, Box<dyn Error>> {
        let state = if path.try_exists()? {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            json!({})
        };
        Ok(Self {
            path: path.into(),
            state,
        })
    }

    fn tick(
        &mut self,
        cfg: &Value,
        problem: Option<&str>,
        now: f64,
        send: impl FnOnce(&Value, &str) -> Result<i64, telegram::DeliveryError>,
    ) -> linkscope_notify::Result<()> {
        let s = &mut self.state;
        // Long gaps between observations interrupt confirmation, including after restart.
        if now - s["checked"].as_f64().unwrap_or(now) > 45.0 {
            s.as_object_mut().unwrap().remove("badSince");
            s.as_object_mut().unwrap().remove("goodSince");
        }
        s["checked"] = json!(now);
        let mut alert = None;
        if let Some(problem) = problem {
            s.as_object_mut().unwrap().remove("goodSince");
            s.as_object_mut().unwrap().remove("recovered");
            let since = s["badSince"].as_f64().unwrap_or(now);
            s["badSince"] = json!(since);
            if now - since >= 60.0 {
                if s["opened"].is_null() {
                    s["opened"] = json!(since);
                }
                s["problem"] = json!(problem);
            }
            if !s["opened"].is_null() && s["announced"] != true {
                alert = Some((
                    "alarm",
                    format!(
                        "⚠️ EPICYCLE · External check failed\n{}",
                        s["problem"].as_str().unwrap_or(problem)
                    ),
                ));
            }
        } else {
            s.as_object_mut().unwrap().remove("badSince");
            let since = s["goodSince"].as_f64().unwrap_or(now);
            s["goodSince"] = json!(since);
            if !s["opened"].is_null() && now - since >= 30.0 {
                s["recovered"] = json!(now);
            }
            if let Some(opened) = s["opened"].as_f64().filter(|_| !s["recovered"].is_null()) {
                if s["announced"] == true {
                    let minutes = (((now - opened) / 60.0) as i64).max(1);
                    alert = Some(("recovery", format!("✅ EPICYCLE · Dashboard recovered\nChecks have passed for 30 seconds.\nOutage duration · ~{minutes} min")));
                } else {
                    *s = json!({"checked":now});
                }
            }
        }
        if let Some((phase, body)) =
            alert.filter(|_| now >= s["retryAt"].as_f64().unwrap_or_default())
        {
            match send(cfg, &format!("{body}\n{}", cfg["origin"].as_str().unwrap())) {
                Ok(_) => {
                    if phase == "alarm" {
                        s["announced"] = json!(true);
                        s.as_object_mut().unwrap().remove("deliveryError");
                    } else {
                        *s = json!({"checked": now});
                    }
                    println!("Watchdog alert delivered · {phase}");
                }
                Err(err) => {
                    s["retryAt"] = json!(now + err.retry_after.unwrap_or(300).max(60) as f64);
                    s["deliveryError"] = json!(err.message);
                    eprintln!("Watchdog alert failed. {err}");
                }
            }
        }
        write_private(&self.path, s)
    }
}

static STOPPED: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    STOPPED.store(true, Ordering::Relaxed);
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let mut cfg: Value = serde_json::from_slice(&fs::read(args.config)?)?;
    validate_config(&mut cfg)?;
    let origin = cfg["origin"].as_str().unwrap();
    if args.test {
        telegram::send(
            &cfg,
            &format!("EPICYCLE · Watchdog test\nWatchdog notifications are working.\n{origin}"),
        )?;
        println!("Watchdog test delivered");
        return Ok(());
    }
    if let Some(dir) = args.state.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut monitor = Monitor::new(&args.state)?;
    // The signal handler only writes to a static atomic. Finish any in-flight
    // delivery and persist its outcome before leaving the process.
    unsafe {
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    while !STOPPED.load(Ordering::Relaxed) {
        let result = fetch_panel(origin);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let problem = match result {
            Ok(data) => health_problem(&data, now.as_millis() as i64),
            Err(_) => Some(UNREACHABLE),
        };
        monitor.tick(&cfg, problem, now.as_secs_f64(), telegram::send)?;
        for _ in 0..15 {
            if STOPPED.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Watchdog error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    fn config() -> Value {
        json!({"origin":"https://monitor.example.test","chatId":"12345678","token":format!("123456:{}", "t".repeat(35))})
    }

    #[test]
    fn validates_origin_and_health_freshness() {
        let mut cfg = config();
        validate_config(&mut cfg).unwrap();
        for origin in [
            "http://example.test",
            "https://x@host",
            "https://host/path",
            "https://host/?token=secret",
        ] {
            cfg["origin"] = json!(origin);
            assert!(validate_config(&mut cfg).is_err());
        }
        for body in [
            json!([]),
            json!({"agents":false,"now":1000000}),
            json!({"agents":0,"now":0}),
            json!({"agents":1,"now":1000000,"lastReport":800000}),
        ] {
            assert!(health_problem(&body, 1_000_000).is_some());
        }
        assert_eq!(
            health_problem(&json!({"agents":0,"now":1000000}), 1_000_000),
            None
        );
        assert_eq!(
            health_problem(
                &json!({"agents":1,"now":1000000,"lastReport":999000}),
                1_000_000
            ),
            None
        );
    }

    fn loopback_problem(status: u16, body: String) -> Option<&'static str> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let fixture = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert!(request[0].starts_with("GET /api/v1/health "));
            assert!(request
                .iter()
                .any(|h| h == "User-Agent: Linkscope-Watchdog/1"));
            write!(
                stream,
                "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let result = fetch_panel(&format!("http://{address}"));
        fixture.join().unwrap();
        match result {
            Ok(data) => health_problem(&data, 1000),
            Err(_) => Some(UNREACHABLE),
        }
    }

    #[test]
    fn fetches_health_over_loopback() {
        let body = r#"{"agents":0,"now":1000}"#;
        assert_eq!(loopback_problem(200, body.into()), None);
        assert_eq!(loopback_problem(503, body.into()), Some(UNREACHABLE));
        assert_eq!(loopback_problem(200, "{".into()), Some(UNREACHABLE));
        assert_eq!(loopback_problem(200, format!("{body:4097}")), Some(INVALID));
    }

    #[test]
    fn outage_confirmation_restart_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut log = vec![];
        let cfg = config();
        for t in (100..=220).step_by(15) {
            let mut monitor = Monitor::new(&path).unwrap();
            let problem = (t < 190).then_some("Dashboard unreachable");
            monitor
                .tick(&cfg, problem, t as f64, |_, body| {
                    log.push((t, body.to_owned()));
                    Ok(1)
                })
                .unwrap();
        }
        assert_eq!(log.len(), 2);
        assert_eq!((log[0].0, log[1].0), (160, 220));
        assert!(log[0].1.contains("Dashboard unreachable"));
        assert!(log[1].1.contains("Dashboard recovered"));
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Monitor::new(&path).unwrap().state, json!({"checked":220.0}));
    }

    #[test]
    fn observation_gap_and_failed_delivery_do_not_trigger_phantom_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut monitor = Monitor::new(&dir.path().join("state.json")).unwrap();
        let mut attempts = vec![];
        for t in [100, 115, 200, 215, 230, 245, 260, 275, 290, 305, 320] {
            let problem = (t < 290).then_some("Panel unavailable");
            monitor
                .tick(&config(), problem, t as f64, |_, _| {
                    attempts.push(t);
                    Err(telegram::DeliveryError {
                        message: "offline",
                        retry_after: Some(60),
                    })
                })
                .unwrap();
        }
        assert_eq!(attempts, vec![260]);
        assert_eq!(monitor.state, json!({"checked":320.0}));
    }

    #[test]
    fn confirmed_recovery_resumes_at_persisted_retry_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        // The original Python monitor stores seconds, including the confirmed
        // recovery time when Telegram has not acknowledged the recovery yet.
        fs::write(
            &path,
            r#"{"checked":220.25,"opened":100.25,"announced":true,
            "goodSince":190.25,"recovered":220.25,"retryAt":300.25,"deliveryError":"offline"}"#,
        )
        .unwrap();
        let mut sent = Vec::new();
        for t in [299.0, 300.25, 315.25] {
            let mut monitor = Monitor::new(&path).unwrap();
            monitor
                .tick(&config(), None, t, |_, body| {
                    sent.push(t);
                    assert!(body.contains("Dashboard recovered"));
                    Ok(1)
                })
                .unwrap();
        }
        assert_eq!(sent, [300.25]);
    }
}
