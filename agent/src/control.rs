use anyhow::{ensure, Result};
use curl::easy::{Easy, HttpVersion, List};
use serde_json::{json, Value};
use std::{
    env, fmt, fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::{Host, Url};

// Preserve the existing OpenSSL trust settings even with bundled libcurl.
pub fn configure_ca(request: &mut Easy) -> Result<()> {
    if let Some(path) = env::var_os("SSL_CERT_FILE") {
        request.cainfo(path)?;
    }
    if let Some(paths) = env::var_os("SSL_CERT_DIR") {
        request.capath(paths)?;
    }
    Ok(())
}

fn control_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https" || url.scheme() == "http" && local),
        "远程上报地址需要 HTTPS，本机回环支持 HTTP"
    );
    Ok(url)
}

#[derive(Debug)]
struct Rejected(u32);

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "面板请求失败 HTTP {}", self.0)
    }
}

impl std::error::Error for Rejected {}

pub struct Panel {
    handle: Easy,
    endpoint: String,
    reporter: String,
    token: String,
    source: &'static str,
    last_stamp: u64,
}

impl Panel {
    pub fn new(url: &str, reporter: &str, token: &str) -> Result<Self> {
        let url = control_url(url)?;
        Ok(Self {
            handle: Easy::new(),
            endpoint: format!("{}/api/v1/", url.as_str().trim_end_matches('/')),
            reporter: reporter.to_owned(),
            token: token.to_owned(),
            source: "system",
            last_stamp: 0,
        })
    }

    pub fn preview(url: &str, tokens: &Path) -> Result<Self> {
        let token = fs::read_to_string(tokens.join("client"))?;
        let mut panel = Self::new(url, "client", token.trim())?;
        ensure!(
            panel.endpoint.starts_with("http://"),
            "仅可模拟本机回环 HTTP 面板"
        );
        panel.source = "simulated";
        Ok(panel)
    }

    pub fn simulate_as(&mut self, tokens: &Path, id: &str) -> Result<()> {
        ensure!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "无效模拟节点 ID"
        );
        self.token = fs::read_to_string(tokens.join(id))?.trim().to_owned();
        self.reporter = id.to_owned();
        Ok(())
    }

    pub fn config(&mut self) -> Result<Value> {
        self.request(Url::parse(&format!("{}config", self.endpoint))?, None)
    }

    fn request(&mut self, url: Url, report: Option<Value>) -> Result<Value> {
        let request = &mut self.handle;
        // Reset per-request options while retaining libcurl's connection and TLS caches.
        request.reset();
        request.url(url.as_str())?;
        request.timeout(Duration::from_secs(5))?;
        request.http_version(HttpVersion::V11)?;
        request.follow_location(false)?;
        request.useragent("linkscope-agent/2")?;
        if url.scheme() == "https" {
            configure_ca(request)?;
            if let Ok(proxy) = env::var("LINKSCOPE_CONTROL_PROXY") {
                request.proxy(&proxy)?;
                request.noproxy("")?;
            }
        } else {
            request.proxy("")?; // Plain HTTP is always loopback.
        }

        let mut headers = List::new();
        ensure!(
            !self.token.is_empty() && self.token.bytes().all(|b| b.is_ascii_graphic()),
            "无效探针凭据"
        );
        headers.append(&format!("Authorization: Bearer {}", self.token))?;
        if let Some(body) = report {
            headers.append("Content-Type: application/json")?;
            request.post_fields_copy(&serde_json::to_vec(&body)?)?;
        }
        request.http_headers(headers)?;
        // Replaying the same timestamp and bytes allows deduplication after a lost receipt.
        let mut data = Vec::new();
        for attempt in 0..2 {
            data.clear();
            let result = {
                let mut transfer = request.transfer();
                transfer.write_function(|bytes| {
                    data.extend_from_slice(bytes);
                    Ok(bytes.len())
                })?;
                transfer.perform()
            };
            match result {
                Err(e)
                    if attempt == 0
                        && (e.is_recv_error()
                            || e.is_send_error()
                            || e.is_partial_file()
                            || e.is_got_nothing()) =>
                {
                    continue
                }
                _ => result?,
            }
            break;
        }
        let status = request.response_code()?;
        if status != 200 {
            return Err(Rejected(status).into());
        }
        Ok(serde_json::from_slice(&data)?)
    }

    pub fn tasks(&mut self, known: Option<&str>) -> Result<Value> {
        let mut url = Url::parse(&format!("{}tasks", self.endpoint))?;
        url.query_pairs_mut()
            .append_pair("reporter", &self.reporter)
            .append_pair("source", self.source);
        if let Some(tag) = known {
            url.query_pairs_mut().append_pair("known", tag);
        }
        self.request(url, None)
    }

    pub fn send(&mut self, mut parts: Value, known: Option<&str>) -> Result<Value> {
        let mut url = Url::parse(&format!("{}reports", self.endpoint))?;
        if self.source == "system" && parts.get("host").is_some() {
            url.query_pairs_mut().append_pair("tasks", "1");
            if let Some(tag) = known {
                url.query_pairs_mut().append_pair("known", tag);
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        self.last_stamp = now.max(self.last_stamp + 1);
        parts["at"] = self.last_stamp.into();
        parts["source"] = self.source.into();
        parts["reporter"] = self.reporter.clone().into();
        self.request(url, Some(parts))
    }

    pub fn heartbeat(&mut self, sample: Value, known: Option<&str>) -> Result<Value> {
        self.send(json!({"host": sample}), known)
    }

    pub fn results(&mut self, batch: Value) -> Result<()> {
        let singles = || {
            batch
                .as_object()
                .unwrap()
                .iter()
                .flat_map(|(group, items)| {
                    items
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(move |(key, result)| (group, key, result))
                })
        };
        match self.send(batch.clone(), None) {
            Ok(_) => Ok(()),
            Err(e)
                if matches!(
                    e.downcast_ref::<Rejected>(),
                    Some(Rejected(400 | 403 | 409 | 413))
                ) && singles().count() > 1 =>
            {
                // A revoked assignment should not prevent unrelated samples being recorded.
                let mut outcome = Ok(());
                for (group, key, result) in singles() {
                    if let Err(error) = self.send(json!({(group): {(key): result}}), None) {
                        outcome = Err(error);
                    }
                }
                outcome
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_origin_must_be_local_or_https() {
        for url in [
            "http://localhost:4186/",
            "http://[::1]/",
            "http://127.1.2.3",
            "https://panel.test/scope",
        ] {
            assert!(control_url(url).is_ok());
        }
        for url in [
            "http://panel.test",
            "https://name@panel.test",
            "https://panel.test/?x=y",
            "https://panel.test/#frag",
            "http://127.0.0.1.example",
            "file:///tmp/panel",
        ] {
            assert!(control_url(url).is_err());
        }
    }
}
