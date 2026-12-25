use crate::{accounts, check, dashboard, ingest, store, tasks, validate, Args, Error, Result};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Request, State},
    http::{header, request::Parts, HeaderMap},
    response::Response,
    Router,
};
use linkscope_notify::Settings;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    signal::unix::{signal, SignalKind},
    sync::Semaphore,
};
use url::{form_urlencoded, Url};

const MAX_BODY: usize = 256_000;
const JSON: &str = "application/json; charset=utf-8";
const CSP:&str="default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'; connect-src 'self'";

struct Panel {
    state: PathBuf,
    hosts: Vec<String>,
    origin: Option<String>,
    files: HashMap<String, PathBuf>,
    viewer_key: Vec<u8>,
    histories: dashboard::HistoryCache,
    settings: Settings,
    evaluated_revision: AtomicI64,
    slots: Arc<Semaphore>,
    history_slots: Arc<Semaphore>,
    probe_reserve: Arc<Semaphore>,
}

fn public_authority(origin: &str) -> Result<String> {
    let msg = "Enter a full HTTPS origin such as https://monitor.example.com";
    let url = Url::parse(origin).map_err(|_| Error::bad(msg))?;
    let raw = origin
        .split_once("://")
        .map(|(_, rest)| rest.strip_suffix('/').unwrap_or(rest))
        .unwrap_or("");
    check(
        url.scheme() == "https"
            && !raw.is_empty()
            && !raw.contains(['@', '/', '\\', '?', '#', '%'])
            && origin.is_ascii()
            && !origin.chars().any(|c| c.is_whitespace() || c.is_control())
            && url.port() != Some(0),
        400,
        msg,
    )?;
    let host = match url.host().ok_or_else(|| Error::bad(msg))? {
        url::Host::Domain(domain) => validate::host_address(domain)?,
        ip => ip.to_string(),
    };
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

fn index(dir: &Path, base: &Path, files: &mut HashMap<String, PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let item = entry?;
        let path = item.path();
        let kind = item.file_type()?;
        if kind.is_dir() {
            index(&path, base, files)?;
        } else if kind.is_file() {
            files.insert(
                format!("/{}", path.strip_prefix(base).unwrap().display()),
                path,
            );
        }
    }
    Ok(())
}

fn reply(status: u16, data: impl Into<Body>, mime: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(
            header::CACHE_CONTROL,
            if mime.starts_with("font/") {
                "private, max-age=86400"
            } else {
                "no-store"
            },
        )
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Frame-Options", "DENY")
        .header("Referrer-Policy", "no-referrer")
        .header("Content-Security-Policy", CSP)
        .body(data.into())
        .unwrap()
}
fn json_response(v: &Value) -> Response {
    reply(200, v.to_string(), JSON)
}
fn admin_response(v: &Value, role: &str) -> Response {
    let mut response = json_response(v);
    response
        .headers_mut()
        .insert("x-linkscope-access", role.parse().unwrap());
    response
}
fn redirect(to: &'static str) -> Response {
    let mut response = reply(303, Body::empty(), JSON);
    response
        .headers_mut()
        .insert(header::LOCATION, to.parse().unwrap());
    response
}
fn with_cookie(token: &str, age: i64) -> Response {
    let mut response = json_response(&json!({"ok":true}));
    response.headers_mut().insert(
        header::SET_COOKIE,
        accounts::cookie(token, age).parse().unwrap(),
    );
    response
}
fn failure(err: Error) -> Response {
    let msg = if err.status >= 500 && err.status != 503 {
        eprintln!("Request failed. {err}");
        "Internal server error"
    } else {
        &err.message
    };
    reply(err.status, json!({"error":msg}).to_string(), JSON)
}

fn header<'a>(headers: &'a HeaderMap, key: &str) -> &'a str {
    headers.get(key).and_then(|h| h.to_str().ok()).unwrap_or("")
}
fn body(headers: &HeaderMap, data: &[u8], limit: usize) -> Result<Value> {
    check(
        header(headers, "content-type")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json"),
        415,
        "Send the request as JSON",
    )?;
    let size = header(headers, "content-length");
    check(
        size.len() < 8 && size.parse() == Ok(data.len()) && (1..=limit).contains(&data.len()),
        413,
        "Invalid request size",
    )?;
    let value = serde_json::from_slice(data).map_err(|_| Error::bad("Invalid JSON"))?;
    validate::obj(&value, "request")?;
    Ok(value)
}
fn bearer(headers: &HeaderMap) -> Result<&str> {
    header(headers, "authorization")
        .strip_prefix("Bearer ")
        .filter(|s| s.len() <= 249)
        .ok_or_else(|| Error::new(401, "Probe credentials required"))
}

fn health(db: &Connection) -> Result<Value> {
    let (agents, last): (i64, Option<i64>) = db.query_row(
        "SELECT count(*),max(l.at) FROM config,json_each(config.body,'$.nodes') n
         LEFT JOIN latest l ON l.kind='host' AND l.id=json_extract(n.value,'$.id')
         WHERE config.id=1 AND json_extract(n.value,'$.kind')='agent'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(json!({"now":store::now_ms(),"agents":agents,"lastReport":last}))
}

fn configuration(db: &Connection) -> Result<Value> {
    let (revision, mut cfg) = store::config(db)?;
    cfg["revision"] = json!(revision);
    cfg["routeTestsEnabled"] = json!(tasks::route_tests_enabled());
    cfg["usage"] = json!({});
    let mut stmt = db.prepare("SELECT id,used FROM meter")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: String = r.get(0)?;
        cfg["usage"][key] = json!(r.get::<_, Option<f64>>(1)?.map(|used| used / store::GIB));
    }
    Ok(cfg)
}

impl Panel {
    fn asset(&self, path: &str, cookie: &str) -> Result<Response> {
        let file = self
            .files
            .get(path)
            .ok_or_else(|| Error::new(404, "Page not found"))?;
        let name = file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if name == "login.html" && self.origin.is_none() {
            return Ok(redirect("/"));
        }
        if matches!(name, "admin.html" | "notifications.html") && self.origin.is_some() {
            let db = store::connect(&self.state)?;
            let Some((role, _)) = accounts::session(&db, cookie)? else {
                return Ok(redirect("/login?next=admin"));
            };
            check(role == "admin", 403, "Administrator access required")?;
        }
        let mime = match file.extension().and_then(|ext| ext.to_str()) {
            Some("webmanifest") => "application/manifest+json",
            Some("woff2") => "font/woff2",
            _ => mime_guess::from_path(file)
                .first_raw()
                .unwrap_or("application/octet-stream"),
        };
        Ok(reply(200, fs::read(file)?, mime))
    }

    fn request(&self, req: Parts, data: Bytes) -> Result<Response> {
        let h = &req.headers;
        let local = self.origin.is_none();
        let host = header(h, "host").to_ascii_lowercase();
        let host = if local {
            &host
        } else {
            host.strip_suffix(":443").unwrap_or(&host)
        };
        check(
            self.hosts.iter().any(|s| s == host),
            403,
            "Site address mismatch",
        )?;
        let origin = self
            .origin
            .clone()
            .unwrap_or_else(|| format!("http://{host}"));
        if local {
            check(
                [
                    "forwarded",
                    "x-forwarded-for",
                    "x-forwarded-host",
                    "x-forwarded-proto",
                ]
                .iter()
                .all(|k| header(h, k).is_empty()),
                403,
                "Remote access requires public mode",
            )?;
        }
        let method = req.method.as_str();
        let path = req.uri.path();
        check(
            matches!(method, "GET" | "POST" | "PUT"),
            405,
            "Method not allowed",
        )?;
        let query = req.uri.query().unwrap_or("");
        check(
            query.split('&').count() <= 12,
            400,
            "Invalid query parameters",
        )?;
        let mut params = HashMap::new();
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            if !v.is_empty() {
                params
                    .entry(k.into_owned())
                    .or_insert_with(|| v.into_owned());
            }
        }
        let param = |k: &str| params.get(k).map(String::as_str).unwrap_or("");
        let same_origin = || {
            check(
                header(h, "origin") == origin,
                403,
                "Request origin mismatch",
            )
        };
        let admin_write = || {
            same_origin()?;
            check(
                header(h, "x-linkscope-admin") == "1",
                403,
                "Save changes from the administration page",
            )
        };
        let allowed = |source: &str| {
            check(
                local || source == "system",
                403,
                "Public mode only accepts reports from system probes",
            )
        };
        let cookie = header(h, "cookie");
        if method == "GET" && !path.starts_with("/api/") {
            return self.asset(path, cookie);
        }
        let mut db = store::connect(&self.state)?;
        if local {
            check(
                !has_accounts(&db)?,
                503,
                "Sign-in is enabled for this directory. Restart the server in public mode.",
            )?;
        }
        if (method, path) == ("GET", "/api/v1/tasks") {
            let token = bearer(h)?;
            let reporter = param("reporter");
            let source = params.get("source").map(String::as_str).unwrap_or("system");
            allowed(source)?;
            accounts::authenticate(&self.state, token, reporter)?;
            let tx = db.transaction()?;
            return Ok(json_response(&tasks::plan(
                &tx,
                reporter,
                source,
                param("known"),
            )?));
        }
        if (method, path) == ("POST", "/api/v1/reports") {
            let token = bearer(h)?;
            let report = body(h, &data, MAX_BODY)?;
            let reporter = report["reporter"].as_str().unwrap_or_default();
            let source = report
                .get("source")
                .map_or("system", |s| s.as_str().unwrap_or_default());
            allowed(source)?;
            accounts::authenticate(&self.state, token, reporter)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ingest::ingest(&tx, &report, reporter, source)?;
            let mut accepted = json!({"accepted":true});
            if report.get("host").is_some() && param("tasks") == "1" {
                accepted["tasks"] = tasks::plan(&tx, reporter, source, param("known"))?;
            }
            tx.commit()?;
            return Ok(json_response(&accepted));
        }
        if !local && (method, path) == ("POST", "/api/v1/login") {
            same_origin()?;
            let token = accounts::login(&mut db, &body(h, &data, 2048)?)?;
            return Ok(with_cookie(&token, accounts::SESSION_SECONDS));
        }
        let session = if local {
            None
        } else {
            accounts::session(&db, cookie)?
        };
        let role = if local {
            "local"
        } else {
            session
                .as_ref()
                .map(|(r, _)| r.as_str())
                .unwrap_or_default()
        };
        if !local && (method, path) == ("POST", "/api/v1/logout") {
            let (_, digest) = session.ok_or_else(|| Error::new(401, "Sign in first"))?;
            same_origin()?;
            db.execute("DELETE FROM web_sessions WHERE digest=?", [digest])?;
            return Ok(with_cookie("", 0));
        }
        if matches!(
            path,
            "/api/v1/config" | "/api/v1/notifications" | "/api/v1/notifications/test"
        ) {
            check(!role.is_empty(), 401, "Sign in as an administrator")?;
            check(
                matches!(role, "admin" | "local"),
                403,
                "Administrator access required",
            )?;
            if method != "GET" {
                admin_write()?;
            }
            if path.ends_with("/test") {
                check(method == "POST", 405, "Method not allowed")?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let id = self.settings.test_message(&tx, self.origin.as_deref())?;
                tx.commit()?;
                return Ok(reply(202, json!({"id":id}).to_string(), JSON));
            }
            check(matches!(method, "GET" | "PUT"), 405, "Method not allowed")?;
            if path.ends_with("/notifications") {
                if method == "PUT" {
                    self.settings.save(&body(h, &data, 8192)?)?;
                }
                return Ok(admin_response(
                    &self.settings.status(&db, &tasks::fixed_ingresses())?,
                    role,
                ));
            }
            let tx = if method == "PUT" {
                let incoming = body(h, &data, MAX_BODY)?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                store::save_config(&tx, &self.state, &incoming)?;
                tx
            } else {
                db.transaction()?
            };
            let cfg = configuration(&tx)?;
            tx.commit()?;
            return Ok(admin_response(&cfg, role));
        }
        check(method == "GET", 404, "Endpoint not found")?;
        let role = if role.is_empty() { "viewer" } else { role };
        let viewer = (role == "viewer").then_some(self.viewer_key.as_slice());
        let tx = db.transaction()?;
        let payload = match path {
            "/api/v1/health" => health(&tx)?,
            "/api/v1/state" => {
                let mut snapshot =
                    dashboard::state(&tx, viewer, params.get("trend").map(String::as_str))?;
                snapshot["accessRole"] = json!(role);
                snapshot["signedIn"] = json!(session.is_some());
                snapshot
            }
            "/api/v1/versions" => {
                let (kind, key) = (param("kind"), param("id"));
                check(
                    matches!(kind, "route" | "link") && (1..=40).contains(&key.chars().count()),
                    400,
                    "Invalid version query",
                )?;
                tasks::versions(&tx, kind, key, &store::config(&tx)?.1)?
            }
            "/api/v1/history" => {
                return Ok(reply(
                    200,
                    dashboard::history_request(&tx, &self.histories, &params, viewer)?,
                    JSON,
                ))
            }
            _ => return Err(Error::new(404, "Endpoint not found")),
        };
        Ok(json_response(&payload))
    }
}

fn has_accounts(db: &Connection) -> Result<bool> {
    Ok(
        db.query_row("SELECT EXISTS(SELECT 1 FROM web_accounts)", [], |r| {
            r.get(0)
        })?,
    )
}

async fn dispatch(State(panel): State<Arc<Panel>>, request: Request) -> Response {
    // Queued history reads still count towards the public request limit.
    // Keep a small, bounded reserve for probes and the independent watchdog.
    let admission = panel.slots.clone().try_acquire_owned().or_else(|full| {
        match (request.method().as_str(), request.uri().path()) {
            ("POST", "/api/v1/reports") | ("GET", "/api/v1/tasks" | "/api/v1/health") => {
                panel.probe_reserve.clone().try_acquire_owned()
            }
            _ => Err(full),
        }
    });
    let Ok(slot) = admission else {
        return failure(Error::new(503, "Too many requests"));
    };
    let (parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(Duration::from_secs(20), to_bytes(body, MAX_BODY)).await
    {
        Ok(Ok(data)) => data,
        Ok(Err(_)) => return failure(Error::new(413, "Invalid request size")),
        Err(_) => return failure(Error::new(408, "Request timeout")),
    };
    // Let a page fan out its dials without four SQLite readers competing
    // for the same pages or occupying the workers needed for heartbeats.
    let history = if parts.uri.path() == "/api/v1/history" {
        Some(panel.history_slots.clone().acquire_owned().await.unwrap())
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let _slots = (slot, history);
        panel.request(parts, bytes).unwrap_or_else(failure)
    })
    .await
    .unwrap_or_else(|_| failure(Error::new(500, "Worker stopped")))
}

fn periodic(
    stop: Arc<AtomicBool>,
    delay: impl Fn() -> Duration + Send + 'static,
    mut work: impl FnMut() -> Result<()> + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            if let Err(e) = work() {
                eprintln!("Background update failed. {e}");
            }
            thread::park_timeout(delay());
        }
    })
}

pub async fn serve(args: Args) -> Result<()> {
    let authority = args
        .public_origin
        .as_deref()
        .map(public_authority)
        .transpose()?;
    // index() serves every regular file in dist. Check the resolved paths
    // before creating any database, credentials or notification settings.
    let assets = args.dist.canonicalize()?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&args.state)?;
    check(
        !args.state.canonicalize()?.starts_with(assets),
        400,
        "Keep --state outside the --dist directory",
    )?;
    let mut db = store::init(&args.state, args.initial_config.as_deref())?;
    if authority.is_some() {
        let admin = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM web_accounts WHERE role='admin')",
            [],
            |r| r.get(0),
        )?;
        check(
            admin,
            400,
            "Set an admin password with linkscope-server password admin first",
        )?;
    } else {
        check(
            !has_accounts(&db)?,
            400,
            "Sign-in is enabled for this state directory. Specify --public-origin.",
        )?;
    }
    let mut files = HashMap::new();
    index(&args.dist, &args.dist, &mut files)?;
    for (uri, name) in [
        ("/", "index.html"),
        ("/admin", "admin.html"),
        ("/admin/", "admin.html"),
        ("/admin/notifications", "notifications.html"),
        ("/login", "login.html"),
    ] {
        let path = files
            .get(&format!("/{name}"))
            .ok_or_else(|| Error::bad(format!("Missing asset {name}")))?;
        files.insert(uri.to_owned(), path.clone());
    }
    let listener = TcpListener::bind(("127.0.0.1", args.port)).await?;
    let port = listener.local_addr()?.port();
    let origin = authority.as_ref().map(|host| format!("https://{host}"));
    let address = origin
        .clone()
        .unwrap_or_else(|| format!("http://localhost:{port}"));
    let hosts = match authority {
        Some(host) => vec![host],
        None => vec![format!("localhost:{port}"), format!("127.0.0.1:{port}")],
    };
    let settings = Settings::new(&args.state)?;
    let viewer_key = db.query_row("SELECT secret FROM privacy_key WHERE id=1", [], |r| {
        r.get(0)
    })?;
    let warmer = store::connect(&args.state)?;
    let mut queue = store::connect(&args.state)?;
    settings.recover_queue(&queue)?;
    let panel = Arc::new(Panel {
        state: args.state,
        hosts,
        origin,
        files,
        viewer_key,
        histories: Default::default(),
        settings,
        evaluated_revision: AtomicI64::new(-1),
        slots: Arc::new(Semaphore::new(100)),
        history_slots: Arc::new(Semaphore::new(2)),
        probe_reserve: Arc::new(Semaphore::new(8)),
    });
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut last = HashMap::new();
    let p = panel.clone();
    let rollup = periodic(
        stop.clone(),
        || Duration::from_secs(5),
        move || {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let snap = dashboard::record_summaries(&tx, &mut last)?;
            p.settings.evaluate(&tx, &snap, p.origin.as_deref())?;
            tx.commit()?;
            p.evaluated_revision
                .store(snap["revision"].as_i64().unwrap(), Ordering::Release);
            Ok(())
        },
    );
    let p = panel.clone();
    let warm = periodic(
        stop.clone(),
        dashboard::HistoryCache::next_check,
        move || p.histories.warm_once(&warmer),
    );
    let p = panel.clone();
    let sender = periodic(
        stop.clone(),
        || Duration::from_secs(1),
        move || {
            p.settings
                .deliver_one(&mut queue, p.evaluated_revision.load(Ordering::Acquire))?;
            Ok(())
        },
    );
    let router = Router::new().fallback(dispatch).with_state(panel);
    println!("EPICYCLE {address}/");
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            std::future::poll_fn(|cx| {
                if term.poll_recv(cx).is_ready() || interrupt.poll_recv(cx).is_ready() {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            })
            .await;
        })
        .await;
    stop.store(true, Ordering::Release);
    for worker in [rollup, warm, sender] {
        worker.thread().unpark();
        worker
            .join()
            .map_err(|_| Error::new(500, "Background worker stopped"))?;
    }
    Ok(result?)
}
