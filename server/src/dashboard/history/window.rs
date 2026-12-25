//! Share the immutable part of a live day between consecutive minutes and
//! resolutions. Keep timestamps and individual observations, never bucket
//! means: every shifted window needs its own boundaries and percentiles.
use super::{Series, DAY, MINUTE};
use crate::Result;
use rusqlite::{params, Connection};
use std::{collections::VecDeque, sync::Mutex};

#[derive(Clone, Copy)]
pub(in crate::dashboard) struct Reading {
    pub at: i64,
    pub values: [Option<f64>; 2],
}

struct Window {
    revision: i64,
    kind: String,
    id: String,
    end: i64,
    rows: Vec<Reading>,
}

#[derive(Default)]
pub(in crate::dashboard) struct Windows(Mutex<VecDeque<Window>>);

impl Windows {
    // Bound the combined capacity across hosts, links and references. This
    // fits five 5s host streams and ten 30s segments in 5 MiB on 64-bit.
    const ROWS: usize = 128 * 1024;

    pub fn expire(&self, revision: i64, now: i64, idle: bool) {
        self.0
            .lock()
            .unwrap()
            .retain(|w| !idle && w.revision == revision && now - w.end <= 10 * MINUTE);
    }

    pub fn with_rows<T>(
        &self,
        db: &Connection,
        series: &Series,
        id: &str,
        end: i64,
        fields: &str,
        render: impl FnOnce(&[Reading]) -> Result<T>,
    ) -> Result<T> {
        let start = end - DAY;
        let matches =
            |w: &Window| w.kind == series.kind && w.id == id && w.revision == series.revision;
        // Move the buffer out during the read. Neither SQLite nor rendering
        // runs under the lock. Older/paused queries cannot replace newer data.
        let previous = {
            let mut windows = self.0.lock().unwrap();
            windows
                .iter()
                .position(|w| matches(w) && w.end <= end)
                .and_then(|i| windows.remove(i))
        };
        let mut window = previous.unwrap_or_else(|| Window {
            revision: series.revision,
            kind: series.kind.clone(),
            id: id.to_owned(),
            end: start,
            rows: Vec::new(),
        });
        // end is rounded *up* by up to one minute. Re-read the complete
        // five-minute report window plus a minute for in-flight commits.
        let after = (window.end - 7 * MINUTE).max(start);
        let rows = &mut window.rows;
        let skip = rows.partition_point(|r| r.at <= start);
        rows.truncate(rows.partition_point(|r| r.at <= after));
        rows.drain(..skip);
        let mut stmt = db.prepare(&format!(
            "SELECT at,{fields} FROM samples WHERE kind=? AND id=? AND at>? AND at<=? ORDER BY at"
        ))?;
        let mut cursor = stmt.query(params![series.kind, id, after, end])?;
        while let Some(row) = cursor.next()? {
            rows.push(Reading {
                at: row.get(0)?,
                values: [row.get(1)?, row.get(2)?],
            });
        }
        let value = render(rows)?;
        if !rows.is_empty() && rows.len() <= Self::ROWS {
            // Allow the next few reports without doubling the allocation.
            rows.shrink_to((rows.len() + 64).min(Self::ROWS));
            window.end = end;
            let mut windows = self.0.lock().unwrap();
            if !windows.iter().any(|w| matches(w) && w.end >= end) {
                windows.retain(|w| !matches(w));
                let mut total =
                    windows.iter().map(|w| w.rows.capacity()).sum::<usize>() + rows.capacity();
                while total > Self::ROWS || windows.len() >= super::MAX_WARM {
                    let Some(old) = windows.pop_front() else {
                        break;
                    };
                    total -= old.rows.capacity();
                }
                windows.push_back(window);
            }
        }
        Ok(value)
    }
}
