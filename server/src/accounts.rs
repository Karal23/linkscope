use crate::{
    check,
    store::{config, now_ms},
    tasks::{id, rows, Graph},
    validate::valid_id,
    Error, Result,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clap::Subcommand;
use openssl::{memcmp, pkcs5, rand::rand_bytes};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, Write},
    path::Path,
};
use tokio::sync::Semaphore;

const COOKIE: &str = "__Host-linkscope";
pub const SESSION_SECONDS: i64 = 12 * 3600;
static PASSWORD_JOBS: Semaphore = Semaphore::const_new(2);

#[derive(Subcommand)]
pub enum Command {
    /// Set or reset a web password, revoking existing sessions for that role.
    Password {
        #[arg(value_parser=["admin","viewer"])]
        role: String,
    },
    /// Issue or update a session collector's route grants.
    AllowAccess {
        name: String,
        #[arg(long = "route", required = true)]
        routes: Vec<String>,
    },
    /// Revoke a session collector and remove its latest snapshot.
    RevokeAccess { name: String },
    /// Replace one probe, client or access collector credential.
    Rotate { name: String },
}

fn random_token() -> Result<String> {
    let mut bytes = [0; 32];
    rand_bytes(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn replace_token(state: &Path, key: &str) -> Result<()> {
    let dir = state.join("tokens");
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(random_token()?.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(key)).map_err(|e| e.error)?;
    Ok(())
}
pub fn remove_token(state: &Path, key: &str) -> Result<()> {
    match fs::remove_file(state.join("tokens").join(key)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
pub fn ensure_tokens(state: &Path, cfg: &Value) -> Result<()> {
    let agents = rows(cfg, "nodes")
        .iter()
        .filter(|n| n["kind"] == "agent")
        .map(id);
    for key in std::iter::once("client").chain(agents) {
        if !state.join("tokens").join(key).try_exists()? {
            replace_token(state, key)?;
        }
    }
    Ok(())
}
fn derive(password: &str, salt: &[u8]) -> Result<[u8; 64]> {
    let mut bytes = [0; 64];
    pkcs5::scrypt(
        password.as_bytes(),
        salt,
        1 << 15,
        8,
        3,
        64 << 20,
        &mut bytes,
    )?;
    Ok(bytes)
}
fn set_password(db: &mut Connection, role: &str, password: &str) -> Result<()> {
    check(
        matches!(role, "admin" | "viewer") && (12..=128).contains(&password.chars().count()),
        400,
        "密码长度应为 12–128 位",
    )?;
    let mut salt = [0; 16];
    rand_bytes(&mut salt)?;
    let proof = derive(password, &salt)?;
    let tx = db.transaction()?;
    tx.execute(
        "INSERT OR REPLACE INTO web_accounts VALUES(?,?,?)",
        params![role, salt.as_slice(), proof.as_slice()],
    )?;
    tx.execute("DELETE FROM web_sessions WHERE role=?", [role])?;
    tx.commit()?;
    Ok(())
}

pub fn manage(db: &mut Connection, state: &Path, cmd: Command) -> Result<()> {
    if let Command::Password { role } = cmd {
        let first = rpassword::prompt_password("新密码（12–128 位） ")?;
        check(
            first == rpassword::prompt_password("再输入一次 ")?,
            400,
            "两次输入不同",
        )?;
        set_password(db, &role, &first)?;
        println!("已更新 {role} 密码，此账户须重新登录。");
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (_, cfg) = config(&tx)?;
    let collector = |name: &str| -> Result<String> {
        check(
            valid_id(name, 32),
            400,
            "采集端名称需为小写字母、数字、短横线或下划线",
        )?;
        Ok(format!("access.{name}"))
    };
    let key = match cmd {
        Command::Rotate { name } => {
            let agent = rows(&cfg, "nodes")
                .iter()
                .any(|n| id(n) == name && n["kind"] == "agent");
            check(
                name == "client"
                    || agent
                    || tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM access_collectors WHERE id=?)",
                        [&name],
                        |r| r.get(0),
                    )?,
                400,
                "该探针不存在",
            )?;
            replace_token(state, &name)?;
            name
        }
        Command::AllowAccess { name, routes } => {
            let key = collector(&name)?;
            let scope: BTreeSet<_> = routes.into_iter().collect();
            check(
                !scope.is_empty()
                    && scope.iter().all(|k| {
                        rows(&cfg, "routes")
                            .iter()
                            .any(|r| r["testSource"] == "system" && id(r) == k)
                    }),
                400,
                "请选择已有的实际线路",
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO access_collectors VALUES(?,?)",
                params![key, json!(scope)],
            )?;
            tx.execute("DELETE FROM latest WHERE kind='access' AND id=?", [&key])?;
            if !state.join("tokens").join(&key).try_exists()? {
                replace_token(state, &key)?;
            }
            key
        }
        Command::RevokeAccess { name } => {
            let key = collector(&name)?;
            tx.execute("DELETE FROM access_collectors WHERE id=?", [&key])?;
            tx.execute("DELETE FROM latest WHERE kind='access' AND id=?", [&key])?;
            tx.execute("DELETE FROM receipts WHERE id=?", [&key])?;
            remove_token(state, &key)?;
            tx.commit()?;
            println!("已撤销");
            return Ok(());
        }
        Command::Password { .. } => unreachable!(),
    };
    tx.commit()?;
    println!("凭据文件 {}", state.join("tokens").join(key).display());
    Ok(())
}

fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && memcmp::eq(a, b)
}
pub fn authenticate(state: &Path, token: &str, reporter: &str) -> Result<()> {
    check(
        !reporter.is_empty() && reporter.len() <= 40,
        400,
        "Enter a valid probe ID",
    )?;
    check(
        valid_id(reporter.strip_prefix("access.").unwrap_or(reporter), 40),
        403,
        "Invalid probe identity",
    )?;
    let path = state.join("tokens").join(reporter);
    check(
        token.is_ascii()
            && path.is_file()
            && equal(
                token.as_bytes(),
                fs::read_to_string(path)?.trim().as_bytes(),
            ),
        403,
        "Invalid probe credentials",
    )
}
pub fn authorize(
    db: &Connection,
    graph: &Graph,
    reporter: &str,
    source: &str,
) -> Result<Option<HashSet<String>>> {
    check(
        matches!(source, "system" | "simulated"),
        400,
        "Invalid report source option",
    )?;
    if reporter.starts_with("access.") {
        let scope: Option<String> = db
            .query_row(
                "SELECT routes FROM access_collectors WHERE id=?",
                [reporter],
                |r| r.get(0),
            )
            .optional()?;
        let scope = scope
            .filter(|_| source == "system")
            .ok_or_else(|| Error::new(403, "Access collector not authorized"))?;
        return Ok(Some(serde_json::from_str(&scope)?));
    }
    check(
        reporter == "client"
            || graph
                .nodes
                .get(reporter)
                .is_some_and(|n| n["kind"] == "agent" && n["source"] == source),
        403,
        "This node does not accept host reports from this source",
    )?;
    Ok(None)
}

pub fn login(db: &mut Connection, data: &Value) -> Result<String> {
    let invalid = || Error::new(401, "Incorrect username or password");
    let role = data["role"]
        .as_str()
        .filter(|r| matches!(*r, "admin" | "viewer"))
        .ok_or_else(invalid)?;
    let password = data["password"]
        .as_str()
        .filter(|p| (1..=128).contains(&p.chars().count()))
        .ok_or_else(invalid)?;
    let permit = PASSWORD_JOBS
        .try_acquire()
        .map_err(|_| Error::new(429, "Too many sign-in requests. Try again shortly."))?;
    let row = db
        .query_row(
            "SELECT salt,verifier FROM web_accounts WHERE role=?",
            [role],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let proof = derive(
        password,
        row.as_ref().map_or(&[0; 16][..], |(s, _)| s.as_slice()),
    )?;
    if !row.is_some_and(|(_, v)| equal(&v, &proof)) {
        return Err(invalid());
    }
    drop(permit);
    let token = random_token()?;
    let now = now_ms();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM web_sessions WHERE expires<=?", [now])?;
    // A concurrent password reset must also invalidate this login.
    let count = tx.execute(
        "INSERT INTO web_sessions SELECT ?,role,? FROM web_accounts WHERE role=? AND verifier=?",
        params![
            Sha256::digest(token.as_bytes()).as_slice(),
            now + SESSION_SECONDS * 1000,
            role,
            proof.as_slice()
        ],
    )?;
    check(count == 1, 401, "Sign in again")?;
    tx.commit()?;
    Ok(token)
}

pub fn session(db: &Connection, cookie: &str) -> Result<Option<(String, Vec<u8>)>> {
    let Some(token) = cookie
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .find_map(|(name, v)| (name == COOKIE).then_some(v))
        .filter(|v| v.len() == 43 && v.is_ascii())
    else {
        return Ok(None);
    };
    let digest = Sha256::digest(token.as_bytes()).to_vec();
    let role: Option<String> = db
        .query_row(
            "SELECT role FROM web_sessions WHERE digest=? AND expires>?",
            params![digest, now_ms()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(role.map(|r| (r, digest)))
}
pub fn cookie(token: &str, age: i64) -> String {
    format!("{COOKIE}={token}; Path=/; Max-Age={age}; Secure; HttpOnly; SameSite=Strict")
}
