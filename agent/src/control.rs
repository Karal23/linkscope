use anyhow::{ensure, Result};
use curl::easy::{Easy, HttpVersion, List};
use serde_json::{json, Value};
use std::{
    env, fmt, fs,
    path::{Path, PathBuf},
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

// Bundled curl probes for both a PEM bundle and a hashed CA directory. OpenSSL
// loads the entire bundle eagerly but looks up just the required issuers in
// the directory. Keep the original bundle for chains only it can validate.
fn deferred_bundle() -> Option<PathBuf> {
    let version = curl::Version::get();
    if !cfg!(target_os = "linux")
        || !version.vendored()
        || !version.ssl_version()?.starts_with("OpenSSL/")
        || env::var_os("SSL_CERT_FILE").is_some()
    {
        return None;
    }
    // A CONNECT proxy would already have received a request before TLS.
    if let Ok(proxy) = env::var("LINKSCOPE_CONTROL_PROXY") {
        if !proxy.is_empty() && !proxy.starts_with("socks") {
            return None;
        }
    } else if ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let ca = openssl_probe::probe();
    ca.cert_dir?;
    ca.cert_file
}

fn use_ca_directory(request: &mut Easy) -> Result<()> {
    // SAFETY: the handle is exclusively borrowed. CURLOPT_CAINFO takes a
    // nullable char pointer; null clears only CAINFO, leaving CAPATH and both
    // peer and hostname verification intact. Easy::cainfo accepts paths only.
    let code = unsafe {
        curl_sys::curl_easy_setopt(
            request.raw(),
            curl_sys::CURLOPT_CAINFO,
            std::ptr::null::<libc::c_char>(),
        )
    };
    if code != curl_sys::CURLE_OK {
        return Err(curl::Error::new(code).into());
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
    deferred_bundle: Option<PathBuf>,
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
            deferred_bundle: (url.scheme() == "https").then(deferred_bundle).flatten(),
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
            if self.deferred_bundle.is_some() {
                use_ca_directory(request)?;
            }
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
        let mut replayed = false;
        loop {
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
                    if self.deferred_bundle.is_some()
                        && (e.is_peer_failed_verification() || e.is_ssl_cacert_badfile())
                        && request.request_size()? == 0 =>
                {
                    // No HTTP bytes sent. Restore curl's full original trust
                    // settings once and retain them for future reconnects.
                    request.cainfo(self.deferred_bundle.take().unwrap())?;
                    continue;
                }
                Err(e)
                    if !replayed
                        && (e.is_recv_error()
                            || e.is_send_error()
                            || e.is_partial_file()
                            || e.is_got_nothing()) =>
                {
                    replayed = true;
                    continue;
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
