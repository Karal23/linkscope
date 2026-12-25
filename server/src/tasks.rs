use crate::{
    check,
    store::{canonical, config},
    Result,
};
use blake2::{
    digest::{consts::U12, Digest},
    Blake2s,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const CARRIERS: [(&str, &str); 2] = [("zj-ct", "Telecom"), ("zj-cu", "Unicom")];
const GROUPS: [(&str, &str); 2] = [("links", "link"), ("routes", "route")];

pub fn route_tests_enabled() -> bool {
    std::env::var("LINKSCOPE_ROUTE_TESTS").as_deref() == Ok("1")
}
pub fn fixed_ingresses() -> Value {
    let mut fixed = json!({});
    if std::env::var("LINKSCOPE_FIXED_INGRESS").as_deref() == Ok("zhejiang") {
        for (key, provider) in CARRIERS {
            fixed[key] = json!({"region":"Zhejiang","provider":provider,"mode":"ICMP","host":format!("{key}-v4.ip.zstaticcdn.com")});
        }
    }
    fixed
}
pub fn series_id(key: &str, version: i64) -> String {
    format!("{key}@{version}")
}

// These accessors are used only on validated, stored topology records.
pub fn rows<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}
fn version(v: &Value) -> i64 {
    v["version"].as_i64().unwrap_or(0)
}
type Index<'a> = HashMap<&'a str, &'a Value>;

pub struct Graph<'a> {
    pub nodes: Index<'a>,
    pub links: Index<'a>,
    pub routes: Index<'a>,
    members: HashMap<&'a str, Vec<&'a str>>,
}
impl<'a> Graph<'a> {
    pub fn new(cfg: &'a Value) -> Self {
        let index = |k: &str| rows(cfg, k).iter().map(|v| (id(v), v)).collect();
        let mut members = HashMap::<_, Vec<_>>::new();
        for route in rows(cfg, "routes") {
            for key in rows(route, "tail") {
                members
                    .entry(key.as_str().unwrap())
                    .or_default()
                    .push(id(route));
            }
        }
        for refs in members.values_mut() {
            refs.sort_unstable();
        }
        Self {
            nodes: index("nodes"),
            links: index("links"),
            routes: index("routes"),
            members,
        }
    }
    pub fn item(&self, kind: &str, key: &str) -> Option<&'a Value> {
        if kind == "route" {
            self.routes.get(key)
        } else {
            self.links.get(key)
        }
        .copied()
    }
    fn path(&self, route: &Value) -> Vec<Value> {
        let mut path = vec![route["entry"].clone()];
        for key in rows(route, "tail") {
            path.push(self.links[key.as_str().unwrap()]["to"].clone());
        }
        path
    }
    fn path_key(&self, route: &Value) -> String {
        let endpoints: Vec<_> = self
            .path(route)
            .iter()
            .map(|key| {
                let node = self.nodes[key.as_str().unwrap()];
                json!([key, node["address"], node["port"]])
            })
            .collect();
        json!([route["tail"], endpoints]).to_string()
    }
    fn label(&self, path: &[Value]) -> String {
        path.iter()
            .map(|key| self.nodes[key.as_str().unwrap()]["name"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join(" → ")
    }
    fn segments(&self, route: &Value) -> Vec<Value> {
        rows(route, "tail")
            .iter()
            .map(|key| {
                let link = self.links[key.as_str().unwrap()];
                json!({"id":key,"version":version(link).min(version(route)), "mode":link["mode"],
                "label":self.label(&[link["from"].clone(),link["to"].clone()])})
            })
            .collect()
    }
    pub fn definition(&self, kind: &str, item: &Value) -> Value {
        if kind == "link" {
            let observer = &item["observer"];
            let target = if observer == &item["to"] {
                &item["from"]
            } else {
                &item["to"]
            };
            let members = self
                .members
                .get(id(item))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let node = self.nodes[target.as_str().unwrap()];
            let source = observer.as_str().map(|o| &self.nodes[o]["source"]);
            let path = if observer.is_null() {
                json!([item["from"], item["to"]])
            } else {
                json!([observer, target])
            };
            json!({"version":version(item),"observer":observer,"target":target,"mode":item["mode"],
                "enabled":!item["mode"].is_null() && (!members.is_empty() || item["standalone"]==true),
                "routeIds":members,"source":source,"host":node["address"],
                "port":(item["mode"]=="TCP").then_some(&node["port"]),"path":path})
        } else {
            let path = self.path(item);
            json!({"version":version(item),"observer":"client","target":path.last(),"path":path,
                "links":item["tail"],"source":item["testSource"],"enabled":item["test"],"proxy":item["testProxy"],
                "testMode":item["testMode"].as_str().unwrap_or("http204"),"url":item["testUrl"]})
        }
    }
    fn archive(&self, db: &Connection, kind: &str, item: &Value, at: i64) -> Result<()> {
        let key = id(item);
        let mut old = self.definition(kind, item);
        old["label"] = json!(self.label(rows(&old, "path")));
        if kind == "route" {
            old["segments"] = json!(self.segments(item));
            old["entryName"] = self.nodes[item["entry"].as_str().unwrap()]["name"].clone();
        }
        db.execute(
            "INSERT INTO task_history VALUES(?,?,?,?,?)",
            params![kind, key, version(item), at, old],
        )?;
        let stored = series_id(key, version(item));
        db.execute("DELETE FROM latest WHERE kind=? AND id=?", [kind, &stored])?;
        if kind == "route" {
            db.execute("DELETE FROM latest WHERE kind='summary' AND id=?", [stored])?;
        }
        db.execute("DELETE FROM events WHERE kind=? AND id=?", [kind, key])?;
        Ok(())
    }
}

pub fn distinct_route_tests(cfg: &Value) -> Result<()> {
    if !route_tests_enabled() {
        return Ok(());
    }
    let graph = Graph::new(cfg);
    let mut bindings = HashMap::new();
    for route in rows(cfg, "routes") {
        if route["test"] != true || route["testSource"] != "system" {
            continue;
        }
        if let (Some(proxy), Some(url)) = (route["testProxy"].as_str(), route["testUrl"].as_str()) {
            let path = graph.path_key(route);
            check(bindings.insert((proxy,url),path.clone()).is_none_or(|old|old==path),400,
                "Two paths share the same test proxy and HTTP 204 URL. Assign a unique combination to each path.")?;
        }
    }
    Ok(())
}

// A listener belongs to a particular sequence of endpoints, including ports.
// Returning to a known path may restore it unless explicitly rebound elsewhere.
fn bind(
    db: &Connection,
    route: &mut Value,
    before: Option<&Value>,
    path: &str,
    moved: bool,
    confirmed: &[Value],
) -> Result<()> {
    if moved
        && !confirmed.contains(&route["id"])
        && (route["testProxy"].is_null()
            || before.is_some_and(|r| route["testProxy"] == r["testProxy"]))
    {
        let proxy: Option<String> = db
            .query_row(
                "SELECT proxy FROM route_bindings WHERE id=? AND path=?",
                [id(route), path],
                |r| r.get(0),
            )
            .optional()?;
        route["testProxy"] = json!(proxy);
    }
    if let Some(proxy) = route["testProxy"].as_str() {
        db.execute(
            "DELETE FROM route_bindings WHERE id=? AND proxy=? AND path<>?",
            [id(route), proxy, path],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO route_bindings VALUES(?,?,?)",
            [id(route), path, proxy],
        )?;
    } else {
        db.execute(
            "DELETE FROM route_bindings WHERE id=? AND path=?",
            [id(route), path],
        )?;
    }
    Ok(())
}

pub fn revise(
    db: &Connection,
    previous: &Value,
    cfg: &mut Value,
    rev: i64,
    now: i64,
    confirmed: &[Value],
) -> Result<()> {
    let old = Graph::new(previous);
    let draft = cfg.clone();
    let new = Graph::new(&draft);
    let mut changed_links = HashSet::new();
    for (group, kind) in GROUPS {
        for before in rows(previous, group) {
            if new.item(kind, id(before)).is_none() {
                old.archive(db, kind, before, now)?;
                if kind == "route" {
                    db.execute("DELETE FROM route_bindings WHERE id=?", [id(before)])?;
                }
            }
        }
        for after in cfg[group].as_array_mut().unwrap() {
            let before = old.item(kind, id(after));
            after["version"] = json!(before.map(version).unwrap_or(rev));
            after["allowLocalChecks"] =
                json!(before.is_some_and(|b| b["allowLocalChecks"] == true));
            let mut moved = false;
            if kind == "route" {
                let path = new.path_key(after);
                moved = before.is_some_and(|b| old.path_key(b) != path);
                bind(db, after, before, &path, moved, confirmed)?;
            }
            if let Some(before) = before {
                let mut a = old.definition(kind, before);
                let mut b = new.definition(kind, after);
                let changed = if kind == "link" {
                    // Route membership alone doesn't change a shared measurement.
                    a.as_object_mut().unwrap().remove("routeIds");
                    b.as_object_mut().unwrap().remove("routeIds");
                    a != b || before["from"] != after["from"]
                } else {
                    a != b
                        || moved
                        || rows(after, "tail")
                            .iter()
                            .any(|k| changed_links.contains(k.as_str().unwrap()))
                };
                if !changed {
                    continue;
                }
                old.archive(db, kind, before, now)?;
            }
            after["version"] = json!(rev);
            after["allowLocalChecks"] = json!(false);
            if kind == "link" {
                changed_links.insert(id(after).to_owned());
            }
        }
    }
    Ok(())
}

pub fn migrate(db: &Connection, cfg: &mut Value, rev: i64, now: i64) -> Result<()> {
    let access: Value = db
        .query_row(
            "SELECT body FROM latest WHERE kind='access' AND id='client'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    for route in cfg["routes"].as_array_mut().unwrap() {
        if route.get("testSource").is_none() {
            let last: Option<Value> = db
                .query_row(
                    "SELECT body FROM latest WHERE kind='route' AND id=?",
                    [id(route)],
                    |r| r.get(0),
                )
                .optional()?;
            let observed = rows(&access, "sessions")
                .iter()
                .any(|s| s["traffic"].get(id(route)).is_some());
            route["testSource"] = json!(last
                .as_ref()
                .or(observed.then_some(&access))
                .and_then(|v| v["source"].as_str())
                .unwrap_or("system"));
        }
    }
    let draft = cfg.clone();
    let graph = Graph::new(&draft);
    for (group, kind) in GROUPS {
        for item in cfg[group].as_array_mut().unwrap() {
            if kind == "link" && item.get("standalone").is_none() {
                item["standalone"] = json!(!graph.members.contains_key(id(item)));
            }
            if item.get("version").is_some() {
                continue;
            }
            let key = id(item);
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM samples WHERE kind=? AND id=?)",
                [kind, key],
                |r| r.get::<_, bool>(0),
            )? {
                graph.archive(db, kind, item, now)?;
            }
            for k in [kind, "summary"] {
                if k == "summary" && kind != "route" {
                    continue;
                }
                db.execute(
                    "UPDATE samples SET id=? WHERE kind=? AND id=?",
                    params![series_id(key, 0), k, key],
                )?;
                db.execute("DELETE FROM latest WHERE kind=? AND id=?", [k, key])?;
            }
            item["version"] = json!(rev);
            item["allowLocalChecks"] = json!(true);
        }
    }
    for route in rows(cfg, "routes") {
        if let Some(proxy) = route["testProxy"].as_str() {
            db.execute(
                "INSERT OR REPLACE INTO route_bindings VALUES(?,?,?)",
                params![id(route), graph.path_key(route), proxy],
            )?;
        }
    }
    db.execute("DELETE FROM latest WHERE kind='access'", [])?;
    db.execute("UPDATE config SET body=? WHERE id=1", [&*cfg])?;
    Ok(())
}

pub fn plan(db: &Connection, reporter: &str, source: &str, known: &str) -> Result<Value> {
    let (rev, cfg) = config(db)?;
    let graph = Graph::new(&cfg);
    let scope = crate::accounts::authorize(db, &graph, reporter, source)?;
    let mut plan = json!({"links":{},"routes":{},"revision":rev});
    if scope.is_none() {
        if source == "system"
            && graph
                .nodes
                .get(reporter)
                .is_some_and(|n| n["kind"] == "agent")
            && graph.routes.values().any(|r| r["entry"] == reporter)
        {
            plan["references"] = fixed_ingresses();
        }
        for (group, kind) in GROUPS {
            if kind == "route" && !route_tests_enabled() {
                continue;
            }
            for item in rows(&cfg, group) {
                if (kind == "link" && item["observer"] != reporter)
                    || (kind == "route" && reporter != "client")
                {
                    continue;
                }
                let mut task = graph.definition(kind, item);
                if task["enabled"] == true && task["source"] == source {
                    task["allowLocalChecks"] = json!(item["allowLocalChecks"] == true);
                    plan[group][id(item)] = task;
                }
            }
        }
    }
    if reporter == "client" || scope.is_some() {
        plan["profiles"] = json!({});
        for r in rows(&cfg, "routes") {
            if r["testSource"] == source && scope.as_ref().is_none_or(|s| s.contains(id(r))) {
                plan["profiles"][id(r)] = json!({"version":version(r),"entry":r["entry"],"direct":rows(r,"tail").is_empty()});
            }
        }
    }
    let tag = hex::encode(Blake2s::<U12>::digest(canonical(&plan)));
    if known == tag {
        return Ok(json!({"unchanged":true}));
    }
    plan["planTag"] = json!(tag);
    Ok(plan)
}

fn archived_segments(db: &Connection, archived: &Value, graph: &Graph) -> Result<Vec<Value>> {
    if archived.get("segments").is_some() {
        return Ok(rows(archived, "segments").to_vec());
    }
    let path = rows(archived, "path");
    let mut names: Vec<_> = archived["label"]
        .as_str()
        .unwrap_or_default()
        .split(" → ")
        .collect();
    if names.len() != path.len() {
        names = path.iter().filter_map(Value::as_str).collect();
    }
    let mut result = vec![];
    for (key, pair) in rows(archived, "links").iter().zip(names.windows(2)) {
        let key = key.as_str().unwrap();
        let v = version(archived);
        let link=match graph.item("link",key).filter(|l|version(l)<=v){
            Some(l)=>l.clone(),
            None=>db.query_row("SELECT body FROM task_history WHERE kind='link' AND id=? AND version<=? ORDER BY version DESC LIMIT 1",
                params![key,v],|r|r.get::<_,Value>(0)).optional()?.unwrap_or_default(),
        };
        result.push(json!({"id":key,"version":link["version"],"mode":link["mode"],"label":format!("{} → {}",pair[0],pair[1])}));
    }
    Ok(result)
}

pub fn history_segments(
    db: &Connection,
    cfg: &Value,
    key: &str,
    v: Option<i64>,
) -> Result<(Option<String>, Vec<Value>)> {
    let graph = Graph::new(cfg);
    if let Some(r) = graph
        .item("route", key)
        .filter(|r| v.is_none_or(|n| n == version(r)))
    {
        return Ok((r["entry"].as_str().map(str::to_owned), graph.segments(r)));
    }
    let archived: Option<Value> = db
        .query_row(
            "SELECT body FROM task_history WHERE kind='route' AND id=? AND version=?",
            params![key, v],
            |r| r.get(0),
        )
        .optional()?;
    match archived {
        Some(a) => Ok((
            a["path"][0].as_str().map(str::to_owned),
            archived_segments(db, &a, &graph)?,
        )),
        None => Ok((None, vec![])),
    }
}

pub fn archive_end(
    db: &Connection,
    kind: &str,
    key: &str,
    v: i64,
    closed: i64,
    until: Option<i64>,
) -> Result<i64> {
    let last: Option<i64> = db.query_row(
        "SELECT max(at) FROM samples WHERE kind=? AND id=? AND at<=?",
        params![kind, series_id(key, v), until.unwrap_or(i64::MAX)],
        |r| r.get(0),
    )?;
    Ok(closed.max(last.unwrap_or_default()))
}

pub fn versions(db: &Connection, kind: &str, key: &str, cfg: &Value) -> Result<Value> {
    let graph = Graph::new(cfg);
    let is_route = kind == "route";
    let mut result = vec![];
    let info = |task: &Value, label: &str| {
        json!({"version":version(task),"closed":null,
        "entry":is_route.then_some(&task["path"][0]),"mode":task["mode"],
        "testMode":is_route.then_some(task["testMode"].as_str().unwrap_or("http204")),"label":label})
    };
    if let Some(item) = graph.item(kind, key) {
        let task = graph.definition(kind, item);
        result.push(info(&task, &graph.label(rows(&task, "path"))));
    }
    let mut stmt = db.prepare(
        "SELECT version,closed,body FROM task_history WHERE kind=? AND id=? ORDER BY version DESC",
    )?;
    let mut archived = stmt.query([kind, key])?;
    while let Some(row) = archived.next()? {
        let (v, closed, a): (i64, i64, Value) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let label = a["label"].as_str().unwrap_or_default();
        let mut item = info(&a, label);
        item["version"] = json!(v);
        item["closed"] = json!(closed);
        item["end"] = json!(archive_end(db, kind, key, v, closed, None)?);
        if is_route {
            item["segments"] = json!(archived_segments(db, &a, &graph)?);
            item["entryName"] = json!(a["entryName"]
                .as_str()
                .unwrap_or_else(|| label.split(" → ").next().unwrap()));
            let estimates:Value=db.query_row("SELECT json_extract(body,'$.estimates') FROM samples WHERE kind='summary' AND id=? ORDER BY at DESC LIMIT 1",
                [series_id(key,v)],|r|r.get(0)).optional()?.unwrap_or_default();
            let mut refs = vec![];
            for (carrier, provider) in CARRIERS {
                let reference = format!(
                    "{}/{carrier}-icmp",
                    item["entry"].as_str().unwrap_or_default()
                );
                if estimates.get(&reference).is_some() {
                    refs.push(json!({"id":reference,"region":"Zhejiang","provider":provider}));
                }
            }
            item["references"] = Value::Array(refs);
        }
        result.push(item);
    }
    Ok(Value::Array(result))
}
