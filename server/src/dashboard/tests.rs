use super::*;

const END: i64 = 1_680_000_000_000;
const MIN: i64 = 60_000;

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("../schema.sql")).unwrap();
    let cfg = json!({"nodes":[{"id":"a","name":"A","kind":"agent"},{"id":"b","name":"B","kind":"shared"}],
        "links":[{"id":"hop","from":"a","to":"b","observer":"a","version":2,"mode":"TCP"}],
        "routes":[{"id":"path","entry":"a","tail":["hop"],"version":3}]});
    db.execute("INSERT INTO config VALUES(1,3,?)", [cfg])
        .unwrap();
    db
}

fn query(db: &Connection, params: &str) -> Value {
    let params = url::form_urlencoded::parse(params.as_bytes())
        .into_owned()
        .collect();
    let body = history_request(db, &HistoryCache::default(), &params, None).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn availability_counts_attached_minutes_across_utc8_midnight() {
    let db = database();
    let midnight = 20_000 * DAY - 480 * MIN;
    let beat = |at| write_sample(&db, "host", "a", at, &json!({})).unwrap();
    beat(midnight - 3 * MIN);
    beat(midnight - 3 * MIN + 5000);
    beat(midnight - MIN);
    let rates = |t| daily_availability(&db, t).unwrap().remove("a").unwrap();
    assert_eq!(rates(midnight)[28..], [Some(2. / 3.), None]);
    beat(midnight);
    beat(midnight + MIN);
    assert_eq!(rates(midnight + MIN - 1000)[29], Some(1.));
    db.execute("UPDATE monitoring SET stop=?", [local_minute(midnight) + 3])
        .unwrap();
    beat(midnight + 2 * DAY);
    assert_eq!(
        rates(midnight + 2 * DAY)[27..],
        [Some(2. / 3.), None, Some(1.)]
    );
}

#[test]
fn tcp_rate_includes_the_preceding_minute_but_excludes_unknown_failures() {
    let db = database();
    for (ago, body) in [
        (60_100, json!({"tcpTimeout":100})),
        (20_000, json!({"tcpTimeout":100})),
        (10_000, json!({"tcpTimeout":0})),
        (8_000, json!({"failureRate":100})),
        (0, json!({"failureRate":0,"latency":5})),
    ] {
        write_sample(&db, "link", "hop@2", END - ago, &body).unwrap();
    }
    let frame = snapshot(&db, END, None).unwrap();
    let hop = list(&frame["links"])
        .iter()
        .find(|l| id(l) == "hop")
        .unwrap();
    assert_eq!(hop["reading"]["tcpLoss"], 100. / 3.);
    assert_eq!(hop["state"], "degraded");
    assert_eq!(frame["summaries"]["path"]["faults"], 1);
    let history = query(
        &db,
        &format!("kind=link&id=hop&resolution=samples&metric=tcpLoss&end={END}"),
    );
    let rates: Vec<_> = list(&history)
        .iter()
        .filter_map(|p| p["v"]["tcpLoss"].as_f64())
        .collect();
    assert_eq!(&rates[3..], &[200. / 3., 100. / 3.]);
    let later = snapshot(&db, END + 40_001, None).unwrap();
    assert_eq!(later["summaries"]["path"]["faults"], 0);
}

#[test]
fn dial_separates_missing_failed_and_slow_rounds_across_versions() {
    let db = database();
    for i in 1..=12 {
        write_sample(
            &db,
            "link",
            "hop@2",
            END - (i + 10) * 300_000,
            &json!({"latency":8}),
        )
        .unwrap();
    }
    write_sample(
        &db,
        "link",
        "hop@2",
        END - 600_000,
        &json!({"packetLoss":100}),
    )
    .unwrap();
    write_sample(&db, "link", "hop@1", END, &json!({"latency":900})).unwrap();
    for i in 0..20 {
        write_sample(
            &db,
            "link",
            "hop@2",
            END - (19 - i) * 30_000,
            &json!({"latency":i,"packetLoss":2*i}),
        )
        .unwrap();
    }
    let dial = |span: &str| {
        query(
            &db,
            &format!("kind=link&id=hop&resolution=dial&end={END}&minutes={span}"),
        )
    };
    let day = dial("1440");
    let week = dial("10080");
    let points = list(&day["points"]);
    assert_eq!(points, &list(&week["points"])[1008 - 144..]);
    assert_eq!(day["baseline"], 8.);
    assert_eq!(points[141]["status"], "gap");
    assert_eq!(points[142]["status"], "rose");
    let p = &points[143];
    assert_eq!(
        (p["p50"].as_f64(), p["p95"].as_f64()),
        (Some(9.5), Some(18.))
    );
    assert_eq!(p["loss"], 19.);
    assert_eq!(p["high"], 7);
    let fine = dial("1440&step=300");
    assert_eq!(list(&fine["points"]).len(), 288);
    assert_eq!(fine["points"][287]["n"], 10);
    assert_eq!(fine["stats"]["avg"], (12. * 8. + 190.) / 32.);
}

#[test]
fn zhejiang_loss_persists_across_window_boundary_and_restarts_after_gap() {
    let db = database();
    for (i, loss) in [
        (0, 100),
        (1, 100),
        (2, 0),
        (3, 0),
        (4, 0),
        (5, 100),
        (7, 100),
        (8, 0),
        (9, 0),
        (10, 0),
    ] {
        let latency = (loss == 0).then_some(10);
        write_sample(
            &db,
            "reference",
            "a/zj-ct-icmp",
            END - (10 - i) * 30_000,
            &json!({"packetLoss":loss,"latency":latency}),
        )
        .unwrap();
    }
    let bars = query(
        &db,
        &format!("kind=reference&id=a/zj-ct-icmp&resolution=bars&end={END}"),
    );
    let statuses: Vec<_> = list(&bars["points"])
        .iter()
        .map(|p| text(&p["status"]))
        .collect();
    assert_eq!(
        statuses,
        ["rose", "amber", "amber", "mint", "amber", "gap", "amber", "amber", "amber", "mint"]
    );
}

#[test]
fn archived_sum_uses_retired_segments_and_exact_cutoff() {
    let db = database();
    let old = json!({"path":["a","b"],"segments":[{"id":"hop","version":1,"mode":"TCP"}]});
    let closed = END - 20_000;
    db.execute(
        "INSERT INTO task_history VALUES('route','path',1,?,?)",
        params![closed, old],
    )
    .unwrap();
    write_sample(&db, "link", "hop@1", closed, &json!({"tcpTimeout":100})).unwrap();
    write_sample(&db, "link", "hop@2", closed, &json!({"latency":10})).unwrap();
    write_sample(
        &db,
        "summary",
        "path@1",
        closed,
        &json!({"segmentSum":null}),
    )
    .unwrap();
    write_sample(
        &db,
        "summary",
        "path@1",
        closed + 1000,
        &json!({"segmentSum":200}),
    )
    .unwrap();
    let bars=query(&db,&format!("kind=summary&id=path&version=1&archive=route/path/1&minutes=60&resolution=bars&end={END}"));
    assert_eq!(bars["end"], closed);
    assert_eq!(bars["stats"]["n"], 1);
    assert_eq!(bars["points"][59]["segmentStatus"], "rose");
    assert!(bars["stats"]["max"].is_null());
}

#[test]
fn peer_dial_joins_fresh_access_to_the_exact_entry() {
    let db = database();
    for (ago, ms) in [(130_000, 1), (110_000, 20), (70_000, 2), (1000, 30)] {
        write_sample(
            &db,
            "summary",
            "path@3",
            END - ago,
            &json!({"segmentSum":ms}),
        )
        .unwrap();
    }
    for (entry, expected) in [("a", vec![31., 51.]), ("other-a", vec![])] {
        let key = format!("peer-access.home-lab-2001:db8::1-{entry}");
        for (ago, ms) in [(120_000, 11), (5000, 21)] {
            write_sample(&db, "peer", &key, END - ago, &json!({"latency":ms})).unwrap();
        }
        let dial = query(
            &db,
            &format!("kind=summary&id=path&resolution=dial&peer={key}&minutes=60&end={END}"),
        );
        let values: Vec<_> = list(&dial["points"])
            .iter()
            .filter_map(|p| p["p50"].as_f64())
            .collect();
        assert_eq!(values, expected);
    }
}

#[test]
fn rollup_keeps_week_only_for_segments_and_references() {
    let db = database();
    for kind in [
        "host",
        "host:system",
        "summary",
        "route",
        "link",
        "reference",
        "peer",
        "access",
    ] {
        for days in [2, 8] {
            db.execute(
                "INSERT INTO samples VALUES(?,'old',?,'{}')",
                params![kind, now_ms() - days * DAY],
            )
            .unwrap();
        }
    }
    record_summaries(&db, &mut HashMap::new()).unwrap();
    let keys:String=db.query_row("SELECT group_concat(kind) FROM (SELECT kind FROM samples WHERE id='old' ORDER BY kind)",[],|r|r.get(0)).unwrap();
    assert_eq!(keys, "link,reference");
    let summaries: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM latest WHERE kind='summary'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(summaries, 0);
}
