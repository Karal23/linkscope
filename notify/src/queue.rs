use crate::{
    destination, enabled, muted_incidents, now_ms, telegram, text, Error, Result, Settings,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

pub(crate) struct Queue<'a> {
    pub db: &'a Connection,
    pub dest: String,
    pub now: i64,
}

impl Queue<'_> {
    pub fn enqueue(
        &self,
        key: &str,
        episode: i64,
        phase: &str,
        title: &str,
        body: &str,
    ) -> Result<i64> {
        self.db.execute(
            "INSERT INTO notification_jobs(incident,episode,phase,title,body,destination,status,attempts,created,due)
             VALUES(?1,?2,?3,?4,?5,?6,'pending',0,?7,?7)",
            params![key, episode, phase, title, body, self.dest, self.now],
        )?;
        Ok(self.db.last_insert_rowid())
    }
}

struct Job {
    id: i64,
    incident: String,
    episode: i64,
    body: String,
    attempts: i64,
    created: i64,
}

// While the request is in flight the rule can recover, escalate, or vanish.
// A recovery queued on the strength of an in-flight alarm is only valid if
// that episode actually reached this destination.
fn reconcile_after_failure(db: &Connection) -> Result<()> {
    db.execute_batch(
        "UPDATE notification_jobs AS job SET status='cancelled',error='Incident changed before delivery'
         WHERE status='pending' AND attempts>0 AND phase IN ('alarm','escalation') AND (
           NOT EXISTS (SELECT 1 FROM notification_state WHERE id=job.incident
                       AND json_extract(body,'$.since')=job.episode AND json_extract(body,'$.level')>0)
           OR EXISTS (SELECT 1 FROM notification_jobs WHERE incident=job.incident
                      AND episode=job.episode AND phase='escalation' AND id>job.id));
         UPDATE notification_jobs AS job SET status='cancelled',error='Recovered before delivery'
         WHERE status='pending' AND phase='recovery'
           AND NOT EXISTS (SELECT 1 FROM notification_jobs WHERE incident=job.incident AND episode=job.episode
                           AND destination=job.destination AND status IN ('sending','sent'))
           AND NOT EXISTS (SELECT 1 FROM notification_state WHERE id=job.incident
                           AND json_extract(body,'$.delivered')=1 AND json_extract(body,'$.destination')=job.destination);"
    )?;
    Ok(())
}

impl Settings {
    pub fn test_message(&self, db: &Connection, origin: Option<&str>) -> Result<i64> {
        let cfg = self.read();
        if text(&cfg["token"]).is_empty() || text(&cfg["chatId"]).is_empty() {
            return Err(Error::new(400, "Save the bot token and chat ID first"));
        }
        let body = format!(
            "EPICYCLE · Test notification\nTelegram notifications are working.\n{}",
            origin.unwrap_or("Local dashboard")
        );
        let now = now_ms();
        // Rate limit and insertion share a write statement, even across concurrent requests.
        let inserted = db.execute(
            "INSERT INTO notification_jobs(incident,episode,phase,title,body,destination,status,attempts,created,due)
             SELECT 'test',?1,'test','Test notification',?2,?3,'pending',0,?1,?1
             WHERE NOT EXISTS (SELECT 1 FROM notification_jobs WHERE phase='test' AND created>?1-30000)",
             params![now, body, destination(&cfg)],
        )?;
        if inserted == 0 {
            return Err(Error::new(
                429,
                "Wait 30 seconds before sending another test",
            ));
        }
        Ok(db.last_insert_rowid())
    }

    pub fn recover_queue(&self, db: &Connection) -> Result<()> {
        let tx = db.unchecked_transaction()?;
        tx.execute_batch(
            "UPDATE notification_jobs SET status='failed',error='Last delivery attempt interrupted'
             WHERE status='sending' AND attempts>=6;
             UPDATE notification_jobs SET status='pending' WHERE status='sending';",
        )?;
        reconcile_after_failure(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn deliver_one(&self, db: &mut Connection, evaluated_revision: i64) -> Result<bool> {
        self.deliver(db, evaluated_revision, now_ms(), telegram::send)
    }

    fn deliver(
        &self,
        db: &mut Connection,
        evaluated_revision: i64,
        now: i64,
        send: impl FnOnce(&Value, &str) -> std::result::Result<i64, telegram::DeliveryError>,
    ) -> Result<bool> {
        // The dispatcher polls every second. Leave the writer free for reports
        // when there is no queued work, which is the normal state.
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM notification_jobs WHERE status='pending')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A restart or a topology edit may have retired pending incidents.
        // Check under the same write lock that claims the job.
        let revision: i64 = tx.query_row("SELECT rev FROM config WHERE id=1", [], |r| r.get(0))?;
        if evaluated_revision != revision {
            return Ok(false);
        }
        let cfg = self.read();
        let dest = destination(&cfg);
        for key in muted_incidents(&cfg) {
            let cancelled = tx.execute("UPDATE notification_jobs SET status='cancelled',error='Link muted' WHERE incident=? AND status='pending'", [&key])?;
            if cancelled > 0 {
                tx.execute(
                    "UPDATE notification_state SET body=json_set(body,'$.announced',0) WHERE id=?",
                    [&key],
                )?;
            }
        }
        tx.execute("UPDATE notification_jobs SET status='cancelled',error='Destination changed' WHERE status='pending' AND destination!=?", [&dest])?;
        if !enabled(&cfg, now) {
            tx.execute_batch(
                "UPDATE notification_state SET body=json_set(body,'$.announced',0)
                 WHERE id IN (SELECT incident FROM notification_jobs WHERE status='pending' AND phase!='test');
                 UPDATE notification_jobs SET status='cancelled',error='Notifications paused or muted' WHERE status='pending' AND phase!='test';"
            )?;
        }
        let job = tx.query_row(
            "SELECT id,incident,episode,body,attempts,created FROM notification_jobs WHERE status='pending' AND due<=? ORDER BY id LIMIT 1",
            [now], |row| Ok(Job {
                id: row.get(0)?, incident: row.get(1)?, episode: row.get(2)?, body: row.get(3)?,
                attempts: row.get::<_,i64>(4)? + 1, created: row.get(5)?,
            }),
        ).optional()?;
        let Some(job) = job else {
            tx.commit()?;
            return Ok(false);
        };
        tx.execute(
            "UPDATE notification_jobs SET status='sending',attempts=attempts+1 WHERE id=?",
            [job.id],
        )?;
        tx.commit()?;

        // Never hold the SQLite write lock while waiting for Telegram.
        match send(&cfg, &job.body) {
            Ok(message_id) => {
                let tx = db.transaction()?;
                tx.execute("UPDATE notification_jobs SET status='sent',sent=?,message_id=?,error=NULL WHERE id=?",
                    params![now_ms(), message_id, job.id])?;
                tx.execute("UPDATE notification_state SET body=json_set(body,'$.delivered',json('true'))
                    WHERE id=? AND json_extract(body,'$.since')=? AND json_extract(body,'$.destination')=?",
                    params![job.incident, job.episode, dest])?;
                tx.commit()?;
            }
            Err(err) => {
                let retry =
                    err.retry_after.is_some() && job.attempts < 6 && now - job.created < 3_600_000;
                let delay = err
                    .retry_after
                    .unwrap_or_default()
                    .max((15 * 2_i64.pow((job.attempts - 1).min(6) as u32)).min(900));
                let tx = db.transaction()?;
                tx.execute(
                    "UPDATE notification_jobs SET status=?,error=?,due=? WHERE id=?",
                    params![
                        if retry { "pending" } else { "failed" },
                        err.message,
                        now + delay * 1000,
                        job.id
                    ],
                )?;
                reconcile_after_failure(&tx)?;
                tx.commit()?;
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::public;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (tempfile::TempDir, Connection, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("test.db")).unwrap();
        db.execute_batch(include_str!("../../server/src/schema.sql"))
            .unwrap();
        db.execute("INSERT INTO config VALUES(1,1,'{}')", [])
            .unwrap();
        let settings = Settings::new(dir.path()).unwrap();
        settings.save(&json!({"revision":0, "enabled":true, "token":format!("123456:{}", "t".repeat(35)), "chatId":"12345678"})).unwrap();
        (dir, db, settings)
    }

    fn never_send(_: &Value, _: &str) -> std::result::Result<i64, telegram::DeliveryError> {
        panic!("Unexpected notification")
    }

    #[test]
    fn queue_waits_for_committed_topology_after_start_and_rewire() {
        let (_dir, mut db, settings) = fixture();
        let now = now_ms();
        let mut frame = json!({"now":now,"nodes":[{"kind":"agent","id":"edge","name":"Edge","last":now-70_000}],"links":[],"routes":[]});
        settings.evaluate(&db, &frame, None).unwrap();
        settings.recover_queue(&db).unwrap();
        assert!(!settings.deliver(&mut db, -1, now, never_send).unwrap());
        db.execute("UPDATE config SET rev=2", []).unwrap();
        assert!(!settings.deliver(&mut db, 1, now, never_send).unwrap());
        frame["nodes"] = json!([]);
        settings.evaluate(&db, &frame, None).unwrap();
        assert!(!settings.deliver(&mut db, 2, now, never_send).unwrap());
        assert_eq!(
            settings.status(&db, &json!({})).unwrap()["deliveries"][0]["status"],
            "cancelled"
        );
    }

    #[test]
    fn recovery_during_failed_send_does_not_deliver_either_stale_job() {
        let (dir, mut db, settings) = fixture();
        let now = now_ms();
        let frame = |time, stamp| {
            json!({"now": time, "routes":[],
            "nodes":[{"kind":"agent","id":"edge","name":"Edge","last":time},{"id":"exit","name":"Exit"}],
            "links":[{"id":"segment","standalone":true,"from":"edge","to":"exit","observer":"edge",
                "mode":"TCP","version":2,"last":stamp,"reading":{"latency":10}}]})
        };
        settings
            .evaluate(&db, &frame(now, now - 100_000), None)
            .unwrap();
        settings
            .deliver(&mut db, 1, now, |_, _| {
                let writer = Connection::open(dir.path().join("test.db")).unwrap();
                settings
                    .evaluate(&writer, &frame(now + 1_000, now + 1_000), None)
                    .unwrap();
                Err(telegram::DeliveryError {
                    message: "offline",
                    retry_after: Some(30),
                })
            })
            .unwrap();
        let status = settings.status(&db, &json!({})).unwrap();
        let jobs = status["deliveries"].as_array().unwrap();
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().all(|j| j["status"] == "cancelled"));
        settings.recover_queue(&db).unwrap();
        assert!(!settings
            .deliver(&mut db, 1, now + 60_000, never_send)
            .unwrap());
    }

    #[test]
    fn refill_cancels_pending_quota_alert_without_recovery() {
        let (_dir, mut db, settings) = fixture();
        let now = now_ms();
        for (time, remaining) in [(now, 5), (now + 1_000, 80)] {
            let frame = json!({"now":time, "nodes":[{"id":"edge","name":"Edge","quotaGiB":100,"remaining":remaining}],
                "routes":[], "links":[]});
            settings.evaluate(&db, &frame, None).unwrap();
        }
        assert!(!settings
            .deliver(&mut db, 1, now + 2_000, never_send)
            .unwrap());
        let status = settings.status(&db, &json!({})).unwrap();
        assert_eq!(status["deliveries"].as_array().unwrap().len(), 1);
        assert_eq!(status["deliveries"][0]["status"], "cancelled");
    }

    #[test]
    fn interrupted_sixth_attempt_stays_terminal_after_restart() {
        let (_dir, mut db, settings) = fixture();
        settings.test_message(&db, None).unwrap();
        db.execute(
            "UPDATE notification_jobs SET status='sending',attempts=6",
            [],
        )
        .unwrap();
        settings.recover_queue(&db).unwrap();
        assert!(!settings.deliver(&mut db, 1, now_ms(), never_send).unwrap());
        assert_eq!(
            settings.status(&db, &json!({})).unwrap()["deliveries"][0]["status"],
            "failed"
        );
    }

    #[test]
    fn brief_link_mute_between_two_evaluations_does_not_lose_the_alarm() {
        let (_dir, mut db, settings) = fixture();
        let now = now_ms();
        let frame = |time: i64| {
            json!({"now":time, "routes":[],
            "nodes":[{"kind":"agent","id":"edge","name":"Edge","last":time},{"id":"exit","name":"Exit"}],
            "links":[{"id":"segment","standalone":true,"from":"edge","to":"exit","observer":"edge",
                "mode":"TCP","version":2,"last":time,"reading":{"failureRate":100}}]})
        };
        for t in [0, 30, 60] {
            settings
                .evaluate(&db, &frame(now + t * 1000), None)
                .unwrap();
        }
        settings
            .save(&json!({"revision":1, "mutedLinks":["segment"]}))
            .unwrap();
        assert!(!settings
            .deliver(&mut db, 1, now + 61_000, never_send)
            .unwrap());
        settings
            .save(&json!({"revision":2, "mutedLinks":[]}))
            .unwrap();
        settings.evaluate(&db, &frame(now + 65_000), None).unwrap();
        assert!(settings
            .deliver(&mut db, 1, now + 66_000, |_, _| Ok(1))
            .unwrap());
        assert!(!settings
            .deliver(&mut db, 1, now + 67_000, never_send)
            .unwrap());
    }

    #[test]
    fn settings_redaction_validation_conflict_and_reload() {
        let (dir, db, settings) = fixture();
        let current = settings.status(&db, &json!({})).unwrap();
        assert!(!current
            .to_string()
            .contains(text(&settings.read()["token"])));
        assert_eq!(current["settings"]["hasToken"], true);
        assert_eq!(
            std::fs::metadata(dir.path().join("notifications.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            settings.save(&json!({"revision":0})).unwrap_err().status,
            409
        );
        for (field, value) in [
            ("enabled", json!("yes")),
            ("token", json!("bad-token")),
            ("topicId", json!(-1)),
            ("chatId", json!("https://bad.test")),
            ("failureRounds", json!(2.1)),
            ("offlineSeconds", json!(1)),
            ("muteUntil", json!(-1)),
            ("mutedLinks", json!(null)),
            ("mutedLinks", json!(["host:edge"])),
            ("mutedLinks", json!(vec!["segment"; 65])),
        ] {
            let mut change = current["settings"].clone();
            change[field] = value;
            assert_eq!(settings.save(&change).unwrap_err().status, 400, "{field}");
        }
        let saved = settings
            .save(&json!({"revision":1, "token":"", "mutedLinks":["c","b","c"]}))
            .unwrap();
        assert_eq!(saved["mutedLinks"], json!(["b", "c"]));
        assert_eq!(saved["hasToken"], true);
        assert_eq!(saved, public(Settings::new(dir.path()).unwrap().read()));
    }

    #[test]
    fn persistent_retry_throttling_and_unlocked_delivery() {
        let (dir, mut db, settings) = fixture();
        settings
            .save(&json!({"revision":1,"enabled":false}))
            .unwrap();
        settings.test_message(&db, None).unwrap();
        assert_eq!(settings.test_message(&db, None).unwrap_err().status, 429);
        db.execute("UPDATE notification_jobs SET status='sending'", [])
            .unwrap();
        settings.recover_queue(&db).unwrap();
        let t = now_ms();
        assert!(settings
            .deliver(&mut db, 1, t, |_, body| {
                assert!(body.contains("Local dashboard"));
                Err(telegram::DeliveryError {
                    message: "rate limited",
                    retry_after: Some(60),
                })
            })
            .unwrap());
        assert!(!settings
            .deliver(&mut db, 1, t + 59_999, never_send)
            .unwrap());
        let reloaded = Settings::new(dir.path()).unwrap();
        assert!(reloaded
            .deliver(&mut db, 1, t + 60_000, |_, _| {
                Connection::open(dir.path().join("test.db"))
                    .unwrap()
                    .execute(
                        "INSERT INTO events VALUES(1,'host','edge','test','mint')",
                        [],
                    )
                    .unwrap();
                Ok(42)
            })
            .unwrap());
        let log = reloaded.status(&db, &json!({})).unwrap();
        assert_eq!(log["deliveries"][0]["attempts"], 2);
        assert_eq!(log["deliveries"][0]["status"], "sent");
        assert!(log["deliveries"][0]["error"].is_null());
    }

    #[test]
    fn muted_pending_alerts_cancel_and_unresolved_fault_resumes_once() {
        let (dir, mut db, settings) = fixture();
        let now = now_ms();
        let frame = |t: i64, failed: bool| {
            json!({
                "now":t, "routes":[],
                "nodes":[{"kind":"agent","id":"edge","name":"Edge","last":t}, {"id":"exit","name":"Exit"}],
                "links":[{"id":"segment","standalone":true,"from":"edge","to":"exit",
                    "observer":"edge","mode":"TCP","version":2,"last":t,
                    "reading":{"latency":10, "failureRate":if failed {100} else {0}}}]
            })
        };
        for t in [0, 30, 60] {
            settings
                .evaluate(&db, &frame(now + t * 1000, true), None)
                .unwrap();
        }
        settings
            .save(&json!({"revision":1, "mutedLinks":["segment"]}))
            .unwrap();
        assert!(!settings
            .deliver(&mut db, 1, now + 65_000, never_send)
            .unwrap());
        let before = settings.status(&db, &json!({})).unwrap();
        assert_eq!(before["deliveries"][0]["status"], "cancelled");
        settings
            .evaluate(&db, &frame(now + 65_000, true), None)
            .unwrap();
        settings
            .save(&json!({"revision":2, "mutedLinks":[]}))
            .unwrap();
        let settings = Settings::new(dir.path()).unwrap();
        let fault = frame(now + 70_000, true);
        settings.evaluate(&db, &fault, None).unwrap();
        settings.evaluate(&db, &fault, None).unwrap();
        assert!(settings
            .deliver(&mut db, 1, now + 70_000, |_, _| Ok(1))
            .unwrap());
        assert!(!settings
            .deliver(&mut db, 1, now + 70_000, never_send)
            .unwrap());
        for t in [90, 120, 150] {
            settings
                .evaluate(&db, &frame(now + t * 1000, false), None)
                .unwrap();
        }
        let log = settings.status(&db, &json!({})).unwrap();
        assert_eq!(log["deliveries"][0]["phase"], "recovery");
        assert_eq!(log["deliveries"].as_array().unwrap().len(), 3);
        settings
            .save(&json!({"revision":3,"chatId":"87654321"}))
            .unwrap();
        assert!(!settings
            .deliver(&mut db, 1, now + 160_000, never_send)
            .unwrap());
        assert_eq!(
            settings.status(&db, &json!({})).unwrap()["deliveries"][0]["error"],
            "Destination changed"
        );
    }

    #[test]
    fn quota_threshold_survives_a_numeric_format_change_until_the_next_reset() {
        let (_dir, db, settings) = fixture();
        let frame = |day: u32, quota: Value| {
            let date = chrono::NaiveDate::from_ymd_opt(2024, 2, day).unwrap();
            json!({
                "now":date.and_hms_opt(0,0,0).unwrap().and_utc().timestamp_millis(),
                "nodes":[{"id":"edge","name":"Edge","quotaGiB":quota,"remaining":10,"resetDay":31}],
                "routes":[], "links":[]
            })
        };
        for (day, quota, count) in [
            (27, json!(100), 1),
            (28, json!(100.0), 1),
            (29, json!(100.0), 2),
        ] {
            settings.evaluate(&db, &frame(day, quota), None).unwrap();
            assert_eq!(
                settings.status(&db, &json!({})).unwrap()["deliveries"]
                    .as_array()
                    .unwrap()
                    .len(),
                count
            );
        }
    }
}
