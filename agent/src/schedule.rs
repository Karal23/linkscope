use crate::{control::Panel, host::LinuxHost, measure};
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

pub const POLL: Duration = Duration::from_secs(5);
pub const MEASURE: Duration = Duration::from_secs(30);
const BATCH: Duration = Duration::from_millis(200);
const WORKERS: usize = 4;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Id {
    group: &'static str,
    key: String,
    version: u64,
}

type Reading = (Id, Option<Value>);

#[derive(Default)]
struct Schedule {
    plan: Value,
    next: HashMap<Id, Instant>,
    queued: VecDeque<(Id, Value)>,
    running: HashSet<Id>,
}

impl Schedule {
    fn poll(&mut self, update: Value, now: Instant) {
        if update["unchanged"] != true {
            self.plan = update;
        }
        let mut wanted = HashMap::new();
        for group in ["links", "routes", "references"] {
            let Some(assignments) = self.plan[group].as_object() else {
                continue;
            };
            for (key, task) in assignments {
                let id = Id {
                    group,
                    key: key.clone(),
                    version: task["version"].as_u64().unwrap_or(0),
                };
                let mut due = self.next.get(&id).copied().unwrap_or(now);
                if now >= due
                    && !self.running.contains(&id)
                    && !self.queued.iter().any(|(other, _)| other == &id)
                {
                    self.queued.push_back((id.clone(), task.clone()));
                    due = now + MEASURE;
                }
                wanted.insert(id, due);
            }
        }
        // In-flight tasks may finish on their archived versions.
        self.queued.retain(|(id, _)| wanted.contains_key(id));
        self.next = wanted;
    }

    fn start(&mut self, checks: &Value, output: &Sender<Reading>) -> Result<()> {
        while self.running.len() < WORKERS {
            let Some((id, task)) = self.queued.pop_front() else {
                break;
            };
            self.running.insert(id.clone());
            let local = checks[id.group][&id.key].clone();
            let output = output.clone();
            thread::Builder::new().spawn(move || {
                let result = measure::assignment(id.group, task, &local);
                let _ = output.send((id, result));
            })?;
        }
        Ok(())
    }
}

fn attempt<T>(result: Result<T>, once: bool) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if once => Err(error),
        Err(error) => {
            eprintln!("探针请求未完成 {error}");
            Ok(None)
        }
    }
}

fn next_reading(inbox: &Receiver<Reading>, deadline: Option<Instant>) -> Result<Option<Reading>> {
    if let Some(end) = deadline {
        // A slow heartbeat followed by a task GET can consume the whole poll
        // interval. Still drain completed workers before starting another poll.
        let budget = end.saturating_duration_since(Instant::now());
        Ok(inbox.recv_timeout(budget).ok())
    } else {
        Ok(Some(inbox.recv()?))
    }
}

pub fn collect(
    panel: &mut Panel,
    mut host: Option<LinuxHost>,
    checks: Value,
    once: bool,
) -> Result<()> {
    let mut schedule = Schedule::default();
    let (output, inbox) = mpsc::channel();
    let mut next_poll = Instant::now();
    let mut first = true;
    loop {
        let now = Instant::now();
        if first || !once && now >= next_poll {
            first = false;
            next_poll = now + POLL;
            let known = schedule.plan["planTag"].as_str();
            let mut update = None;
            if let Some(host) = &mut host {
                // A removed NIC requires rediscovery on service restart. Only
                // control requests should use the retry-on-next-poll path.
                let sample = host.read()?;
                if let Some(mut reply) = attempt(panel.heartbeat(sample, known), once)? {
                    if !reply["tasks"].is_null() {
                        update = Some(reply["tasks"].take());
                    }
                }
            }
            if update.is_none() {
                update = attempt(panel.tasks(known), once)?;
            }
            if let Some(plan) = update {
                schedule.poll(plan, now);
            }
            schedule.start(&checks, &output)?;
        }

        if schedule.running.is_empty() {
            if once {
                return Ok(());
            }
            thread::sleep(next_poll.saturating_duration_since(Instant::now()));
            continue;
        }

        // Only this thread publishes. Slow checks must not hold up a heartbeat or a fast result.
        let mut deadline = (!once).then_some(next_poll);
        let mut batch = json!({});
        while !schedule.running.is_empty() {
            let Some((id, result)) = next_reading(&inbox, deadline)? else {
                break;
            };
            let until = Instant::now() + BATCH;
            deadline = Some(deadline.map_or(until, |end| end.min(until)));
            schedule.running.remove(&id);
            schedule.start(&checks, &output)?;
            if let Some(value) = result {
                if batch[id.group].get(&id.key).is_some() {
                    // Two versions of one assignment require different receipt timestamps.
                    attempt(panel.results(batch), once)?;
                    batch = json!({});
                }
                batch[id.group][id.key] = value;
            }
        }
        if !batch.as_object().unwrap().is_empty() {
            attempt(panel.results(batch), once)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overdue_poll_does_not_starve_completed_workers() {
        let (tx, rx) = mpsc::channel();
        let overdue = Some(Instant::now() - POLL);
        let id = Id {
            group: "links",
            key: "fast".into(),
            version: 1,
        };
        tx.send((id, Some(json!({"latency":2})))).unwrap();
        let (id, _) = next_reading(&rx, overdue).unwrap().unwrap();
        assert_eq!(id.key, "fast");
        assert!(next_reading(&rx, overdue).unwrap().is_none());
    }

    #[test]
    fn polls_reuse_the_plan_and_rewired_tasks_start_immediately() {
        let mut schedule = Schedule::default();
        let start = Instant::now();
        let mut seen = Vec::new();
        for second in (0..=60).step_by(5) {
            let update = if second == 0 || second == 10 {
                json!({
                    "links": {"e":{"version": if second == 0 {1} else {2}}},
                    "routes": {"r":{"version":1}},
                    "references": {"zj-cu": {}}
                })
            } else {
                json!({"unchanged":true})
            };
            schedule.poll(update, start + Duration::from_secs(second));
            for (id, _) in schedule.queued.drain(..) {
                seen.push((second, id.key, id.version));
            }
        }
        let by_key = |k| {
            seen.iter()
                .filter(|(_, key, _)| key == k)
                .map(|(s, _, v)| (*s, *v))
                .collect::<Vec<_>>()
        };
        assert_eq!(by_key("e"), [(0, 1), (10, 2), (40, 2)]);
        assert_eq!(by_key("r"), [(0, 1), (30, 1), (60, 1)]);
        assert_eq!(by_key("zj-cu"), [(0, 0), (30, 0), (60, 0)]);
    }

    #[test]
    fn cancellation_applies_only_to_queued_tasks() {
        let mut schedule = Schedule::default();
        let now = Instant::now();
        schedule.poll(
            json!({"links": {"a":{"version":1}, "b":{"version":1}}}),
            now,
        );
        schedule
            .running
            .insert(schedule.queued.pop_front().unwrap().0);
        schedule.poll(json!({"links": {}}), now + POLL);
        assert_eq!(schedule.running.len(), 1);
        assert!(schedule.queued.is_empty());
    }
}
