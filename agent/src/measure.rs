use curl::easy::{Easy, List};
use serde_json::{json, Value};
use std::{
    io::{self, ErrorKind},
    net::{TcpStream, ToSocketAddrs},
    process::Command,
    sync::Once,
    time::{Duration, Instant},
};
use url::Url;

fn millis(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 100_000.0).round() / 100.0
}

fn tcp_failure(error: ErrorKind) -> Value {
    match error {
        ErrorKind::TimedOut => json!({"latency": null, "failureRate": 100, "tcpTimeout": 100}),
        ErrorKind::ConnectionRefused => {
            json!({"latency": null, "failureRate": 100, "tcpTimeout": 0})
        }
        _ => json!({"latency": null, "failureRate": 100}),
    }
}

fn tcp(host: &str, port: u16) -> Value {
    let start = Instant::now();
    let result = (host, port).to_socket_addrs().and_then(|addresses| {
        let mut failure = io::Error::from(ErrorKind::AddrNotAvailable);
        for addr in addresses {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(_) => return Ok(()),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    });
    match result {
        Ok(()) => json!({"latency": millis(start), "failureRate": 0, "tcpTimeout": 0}),
        Err(error) => tcp_failure(error.kind()),
    }
}

fn ping_reading(output: &str) -> Value {
    let loss = output
        .split_once("% packet loss")
        .and_then(|(left, _)| left.split_whitespace().next_back()?.parse::<f64>().ok());
    let rtt = output.lines().find_map(|line| {
        let (_, values) = line.split_once(" = ")?;
        values.split('/').nth(1)?.parse::<f64>().ok()
    });
    json!({"latency": rtt, "packetLoss": loss})
}

fn link(task: &Value, mode: &str) -> Option<Value> {
    let host = task["host"].as_str().filter(|s| !s.is_empty())?;
    match mode {
        "TCP" => {
            // A legacy --checks file can contain a decimal string port.
            let port = match &task["port"] {
                Value::String(s) => s.parse().ok()?,
                value => value.as_u64()?.try_into().ok()?,
            };
            (port != 0).then(|| tcp(host, port))
        }
        "ICMP" => {
            let out = Command::new("timeout")
                .args([
                    "5", "ping", "-n", "-c", "3", "-i", "0.2", "-W", "1", "--", host,
                ])
                .env("LC_ALL", "C")
                .output()
                .ok()?;
            if !out.status.success() {
                let error = String::from_utf8_lossy(&out.stderr);
                if error.contains("Operation not permitted") || error.contains("Permission denied")
                {
                    static WARN: Once = Once::new();
                    WARN.call_once(|| eprintln!("无法以当前用户执行 ICMP 探测，请检查 ping 权限及 net.ipv4.ping_group_range"));
                }
                // timeout(1) reports expiry or a missing executable separately from ping loss.
                if matches!(out.status.code(), Some(124..=127)) {
                    return None;
                }
            }
            Some(ping_reading(&String::from_utf8_lossy(&out.stdout)))
        }
        _ => None,
    }
}

fn route(task: &Value) -> Option<Value> {
    let proxy = Url::parse(task["proxy"].as_str()?).ok()?;
    let target = Url::parse(task["url"].as_str()?).ok()?;
    let tls = task["testMode"] == "tls";
    if proxy.scheme() != "http"
        || !matches!(target.scheme(), "http" | "https")
        || (tls && target.scheme() != "https")
    {
        return None;
    }
    let mut request = Easy::new();
    crate::control::configure_ca(&mut request).ok()?;
    request.url(target.as_str()).ok()?;
    request.proxy(proxy.as_str()).ok()?;
    request.proxy_port(proxy.port_or_known_default()?).ok()?;
    request.noproxy("").ok()?;
    request.timeout(Duration::from_secs(3)).ok()?;
    if tls {
        // Wait for a verified TLS handshake through CONNECT, without an HTTP GET.
        request.connect_only(true).ok()?;
    } else {
        let mut headers = List::new();
        headers.append("Connection: close").ok()?;
        request.http_headers(headers).ok()?;
        request.write_function(|_| Ok(0)).ok()?; // 204 has no body.
    }
    let start = Instant::now();
    Some(match request.perform() {
        Ok(()) if tls || request.response_code().ok()? == 204 => {
            json!({"status": "ok", "latency": millis(start)})
        }
        Err(error) if error.is_operation_timedout() => json!({"status": "timeout"}),
        _ => json!({"status": "failed"}),
    })
}

pub fn assignment(group: &str, mut task: Value, local: &Value) -> Option<Value> {
    if group == "references" {
        let mode = task["mode"].as_str().unwrap_or("TCP");
        let mut result = link(&task, mode).unwrap_or_else(|| json!({"latency": null}));
        result["mode"] = json!(mode);
        result["region"] = task["region"].clone();
        result["provider"] = task["provider"].clone();
        return Some(result);
    }

    // A local definition can fill omissions only on its own version or a migrated task.
    if (local["version"] == task["version"] || task["allowLocalChecks"] == true)
        && (group == "routes" || local["mode"] == task["mode"])
    {
        let fields = if group == "links" {
            ["host", "port"]
        } else {
            ["proxy", "url"]
        };
        for field in fields {
            if task[field].is_null() || task[field] == "" {
                task[field] = local[field].clone();
            }
        }
    }
    let result = if group == "routes" {
        route(&task)?
    } else {
        link(&task, task["mode"].as_str()?)?
    };
    Some(task_result(&task, result))
}

pub fn task_result(task: &Value, mut result: Value) -> Value {
    for field in ["version", "observer", "target"] {
        result[field] = task[field].clone();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tcp_distinguishes_refusal_timeout_and_local_error() {
        assert_eq!(tcp_failure(ErrorKind::TimedOut)["tcpTimeout"], 100);
        assert_eq!(tcp_failure(ErrorKind::ConnectionRefused)["tcpTimeout"], 0);
        assert!(tcp_failure(ErrorKind::NetworkUnreachable)
            .get("tcpTimeout")
            .is_none());
    }

    #[test]
    fn checks_cannot_override_a_plan_or_follow_another_version() {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut task = json!({"version": 2, "mode": "TCP", "observer": "a", "target": "b"});
        let local = json!({"version": 1, "mode": "TCP", "host": "127.0.0.1",
            "port": server.local_addr().unwrap().port()});
        assert!(assignment("links", task.clone(), &local).is_none());
        task["allowLocalChecks"] = json!(true);
        let result = assignment("links", task.clone(), &local).unwrap();
        assert_eq!(result["version"], 2);
        assert_eq!(result["failureRate"], 0);
        assert!(result.get("host").is_none());
        task["mode"] = json!("ICMP");
        assert!(assignment("links", task, &local).is_none());
    }

    #[test]
    fn versioned_local_checks_support_decimal_string_ports() {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let local = json!({"version":3,"mode":"TCP","host":"127.0.0.1",
            "port":server.local_addr().unwrap().port().to_string()});
        let task = json!({"version":3,"mode":"TCP","host":"","port":null,
            "observer":"edge","target":"loop","allowLocalChecks":false});
        let result = assignment("links", task, &local).unwrap();
        assert_eq!(result["failureRate"], 0);
        assert_eq!(result["version"], 3);
    }

    #[test]
    fn icmp_reads_both_partial_and_total_loss() {
        let sample = "3 packets transmitted, 2 received, 33.3333% packet loss, time 410ms\nrtt min/avg/max/mdev = 3.01/4.22/5.43/0.17 ms";
        assert_eq!(
            ping_reading(sample),
            json!({"latency":4.22, "packetLoss":33.3333})
        );
        assert_eq!(
            ping_reading("3 transmitted, 100% packet loss"),
            json!({"latency":null, "packetLoss":100.0})
        );
    }
}
