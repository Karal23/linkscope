//! Replay real snapshots, saved states and queued jobs without any transport.
use linkscope_notify::Settings;
use rusqlite::Connection;
use serde_json::Value;
use std::process::Command;

#[test]
fn python_incidents_and_job_compatibility() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/capture.py");
    let result = Command::new("python3")
        .args(["-B", "-I"])
        .arg(script)
        .env_remove("LINKSCOPE_FIXED_INGRESS")
        .env_remove("LINKSCOPE_ROUTE_TESTS")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let dir = tempfile::tempdir().unwrap();
    let cases = String::from_utf8(result.stdout).unwrap();
    assert!(!cases.is_empty());
    for (index, line) in cases.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(case["sql"].as_str().unwrap()).unwrap();
        std::fs::write(
            dir.path().join("notifications.json"),
            case["settings"].to_string(),
        )
        .unwrap();
        let settings = Settings::new(dir.path()).unwrap();
        settings
            .evaluate(&db, &case["snap"], case["origin"].as_str())
            .unwrap();
        assert_eq!(
            settings.status(&db, &case["fixed"]).unwrap(),
            case["status"],
            "snapshot {index}"
        );
        let messages: Value = db
            .query_row(
                "SELECT json_group_array(json_array(incident,episode,destination,body,due))
             FROM (SELECT * FROM notification_jobs ORDER BY id)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(messages, case["messages"], "snapshot {index}");
        let states: Value = db
            .query_row(
                "SELECT json_group_object(id,json(body)) FROM notification_state",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let expected = case["states"].as_object().unwrap();
        assert_eq!(states.as_object().unwrap().len(), expected.len());
        for (key, incident) in expected {
            for (field, value) in incident.as_object().unwrap() {
                assert_eq!(&states[key][field], value, "snapshot {index} {key} {field}");
            }
        }
    }
    eprintln!(
        "Compared {} notifications evaluations",
        cases.lines().count()
    );
}

#[test]
fn python_queue_and_recovery_timer_survive_upgrade_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = |stage: &str| {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/migration.py");
        assert!(Command::new("python3")
            .args(["-B", "-I"])
            .arg(script)
            .arg(dir.path())
            .arg(stage)
            .status()
            .unwrap()
            .success());
    };
    legacy("prepare");
    {
        let db = Connection::open(dir.path().join("linkscope.sqlite3")).unwrap();
        let settings = Settings::new(dir.path()).unwrap();
        settings.recover_queue(&db).unwrap();
        settings
            .save(&serde_json::json!({"revision":1,"token":""}))
            .unwrap();
        let now = 1_700_000_000_000_i64;
        for (at, last) in [(now + 45_000, now - 70_000), (now + 55_000, now + 55_000)] {
            let frame = serde_json::json!({"now":at,"routes":[],"links":[],
                "nodes":[{"id":"edge","kind":"agent","name":"Entry","last":last}]});
            settings.evaluate(&db, &frame, None).unwrap();
        }
        let log = settings.status(&db, &serde_json::json!({})).unwrap();
        assert_eq!(log["deliveries"].as_array().unwrap().len(), 1);
        assert_eq!(log["deliveries"][0]["status"], "pending");
        assert_eq!(log["deliveries"][0]["attempts"], 1);
    }
    legacy("rollback");
}
