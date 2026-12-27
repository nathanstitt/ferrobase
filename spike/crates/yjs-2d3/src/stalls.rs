//! S4 (Task 4c): the cause of the largest append latencies. From the records of one load run (each writer append
//! transaction with its phases, each row and search write, each WAL checkpoint, the compaction, the WAL size and the
//! host each second) it writes a text for the part, so that the log of a run on the Linux machine carries it all.
//!
//! The phases of an append transaction (`room::Transaction`, `store::AppendTimes`):
//! - queue: from the send of its oldest batch (under the room lock) to the pick-up by the Yjs writer task; a job of
//!   the writer task (the compaction of the 17 MB room) and the transaction before it are in it;
//! - data-writer wait: from the call of `Database::system_write` to the start of its SQL on the writer thread of
//!   `ferrobase-data`; the row and search writes (and the compaction commit) that are before it in that queue;
//! - Yjs SQL: the `_yjs_updates` inserts and the `_yjs_documents` updates;
//! - commit: from the end of the SQL to the return: the COMMIT (WAL write; `synchronous=NORMAL` has no fsync at a
//!   commit), any WAL checkpoint that the commit ran (its fsyncs), and the end work of `ferrobase-data`.
//!
//! The wait for the room lock is per batch (`Typed::top`), not per transaction.
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::machine_load::Sample;
use crate::report::{Stats, micros, ms};
use crate::room::Transaction;
use crate::store::{WalCheckpoint, WalEvents};

/// One measured append: when it arrived at the room, its latency to the commit return, its wait for the room lock.
#[derive(Debug, Clone, Copy)]
pub struct Append {
    pub arrived: Instant,
    pub latency: u64,
    pub lock_wait: u64,
}

/// Keeps the `keep` largest appends by latency.
pub fn keep_largest(top: &mut Vec<Append>, append: Append, keep: usize) {
    if top.len() < keep {
        top.push(append);
        return;
    }
    if let Some((index, smallest)) = top.iter().enumerate().min_by_key(|(_, a)| a.latency)
        && smallest.latency < append.latency
    {
        top[index] = append;
    }
}

/// One row or search write: its start, its time in microseconds, and its kind.
#[derive(Debug, Clone, Copy)]
pub struct RowWrite {
    pub started: Instant,
    pub took: u64,
    pub search: bool,
}

/// The times of the compaction job of the 17 MB room, on the Yjs writer task.
#[derive(Debug, Clone, Copy)]
pub struct CompactionTimes {
    pub job_started: Instant,
    pub locked: Instant,
    pub encoded: Instant,
    pub committed: Instant,
}

/// The records of one run.
pub struct Timeline<'a> {
    /// The start of the measured window.
    pub origin: Instant,
    pub transactions: &'a [Transaction],
    pub appends: &'a [Append],
    pub lock_waits: &'a Stats,
    pub rows: &'a [RowWrite],
    pub wal_events: &'a WalEvents,
    pub autocheckpoint: i32,
    /// Who ran the checkpoints of `wal_events` (S4: the commits of the writer; Task 4h: the checkpoint task too).
    pub checkpointer: &'a str,
    pub compaction: Option<CompactionTimes>,
    pub wal: &'a [(Instant, u64)],
    pub samples: &'a [Sample],
}

const LIST: usize = 10;

fn overlaps(start: Instant, end: Instant, from: Instant, to: Instant) -> bool {
    start < to && end > from
}

fn dur_ms(d: Duration) -> String {
    ms(micros(d))
}

impl Timeline<'_> {
    /// Seconds from the start of the measured window (negative in the warm-up).
    fn at(&self, t: Instant) -> String {
        match t.checked_duration_since(self.origin) {
            Some(d) => format!("{:.3} s", d.as_secs_f64()),
            None => format!("-{:.3} s", self.origin.duration_since(t).as_secs_f64()),
        }
    }

    /// The pressure stall (ms in that second: cpu some / io some / io full / memory some) and the load of the second
    /// that holds `t`.
    fn host_at(&self, t: Instant) -> String {
        let pair = self.samples.windows(2).find(|w| w[0].at.is_some_and(|a| a <= t) && w[1].at.is_some_and(|b| t < b));
        match pair {
            Some([a, b]) => {
                let load = a.load1.map_or("?".into(), |l| format!("{l:.1}"));
                match (a.pressure, b.pressure) {
                    (Some(p), Some(q)) => format!(
                        "pressure in that second cpu {} / io {} / io full {} / memory {} ms, load {load}",
                        q.cpu_some.saturating_sub(p.cpu_some) / 1000,
                        q.io_some.saturating_sub(p.io_some) / 1000,
                        q.io_full.saturating_sub(p.io_full) / 1000,
                        q.memory_some.saturating_sub(p.memory_some) / 1000
                    ),
                    _ => format!("no pressure file, load {load}"),
                }
            }
            _ => "no host sample".into(),
        }
    }

    /// The WAL frames after the last sampled commit at or before `t` (the hook), and the WAL file size of that second
    /// (a high-water mark: with `journal_size_limit` the file does not shrink after a checkpoint).
    fn wal_at(&self, t: Instant) -> String {
        let frames = self.wal_events.frames.iter().rev().find(|(at, _)| *at <= t).map_or("?".into(), |(_, f)| f.to_string());
        let file =
            self.wal.iter().rev().find(|(at, _)| *at <= t).map_or("?".into(), |(_, b)| format!("{:.1} MiB", *b as f64 / 1_048_576.0));
        format!("{frames} frames (file {file})")
    }

    /// What ran in `[from, to]`: WAL checkpoints, row and search writes, the compaction, the WAL size and the host.
    fn context(&self, from: Instant, to: Instant) -> String {
        let mut parts = Vec::new();
        let checkpoints: Vec<&WalCheckpoint> =
            self.wal_events.checkpoints.iter().filter(|c| overlaps(c.started, c.started + c.took, from, to)).collect();
        if let Some(longest) = checkpoints.iter().max_by_key(|c| c.took) {
            let kinds: Vec<String> = ["PASSIVE, by the commit", "PASSIVE, by the task", "RESTART, by the task"]
                .iter()
                .filter_map(|who| {
                    let count = checkpoints.iter().filter(|c| c.who() == *who).count();
                    (count > 0).then(|| format!("{count} {who}"))
                })
                .collect();
            parts.push(format!(
                "{} WAL checkpoint(s) ({}), longest {} ({} frames; {})",
                checkpoints.len(),
                kinds.join("; "),
                dur_ms(longest.took),
                longest.pages,
                longest.who()
            ));
        }
        let rows: Vec<&RowWrite> =
            self.rows.iter().filter(|r| overlaps(r.started, r.started + Duration::from_micros(r.took), from, to)).collect();
        if !rows.is_empty() {
            let search = rows.iter().filter(|r| r.search).count();
            let longest = rows.iter().map(|r| r.took).max().unwrap_or(0);
            parts.push(format!("{} row writes ({search} search), longest {}", rows.len(), ms(longest)));
        }
        if let Some(c) = self.compaction {
            for (name, start, end) in [
                ("compaction room-lock wait", c.job_started, c.locked),
                ("compaction encode", c.locked, c.encoded),
                ("compaction commit", c.encoded, c.committed),
            ] {
                if overlaps(start, end, from, to) {
                    parts.push(name.to_string());
                }
            }
        }
        parts.push(format!("WAL {}", self.wal_at(from)));
        parts.push(self.host_at(from));
        parts.join("; ")
    }

    fn phases(t: &Transaction) -> Option<(Duration, Duration, Duration, Duration)> {
        let times = t.times?;
        Some((
            t.oldest_queued,
            times.began.saturating_duration_since(times.called),
            times.sql_done.saturating_duration_since(times.began),
            times.returned.saturating_duration_since(times.sql_done),
        ))
    }

    fn total(t: &Transaction) -> Duration {
        t.times.map_or(Duration::ZERO, |times| times.returned.saturating_duration_since(t.picked))
    }

    fn transaction_line(&self, t: &Transaction) -> String {
        match Self::phases(t) {
            Some((queue, wait, sql, commit)) => format!(
                "at {}: {} batches; queue {}, data-writer wait {}, Yjs SQL {}, commit {}",
                self.at(t.picked),
                t.batches,
                dur_ms(queue),
                dur_ms(wait),
                dur_ms(sql),
                dur_ms(commit)
            ),
            None => format!("at {}: {} batches; failed", self.at(t.picked), t.batches),
        }
    }

    /// The text for the part.
    pub fn text(&self) -> String {
        let mut out = String::from("- Stall analysis (Task 4c):\n");
        let measured: Vec<&Transaction> = self.transactions.iter().filter(|t| t.picked >= self.origin).collect();
        let stats = |f: fn(&(Duration, Duration, Duration, Duration)) -> Duration| {
            let values: Vec<u64> = measured.iter().filter_map(|t| Self::phases(t)).map(|p| micros(f(&p))).collect();
            Stats::of(&values)
        };
        let line = |s: Stats| format!("p50 {} / p99 {} / max {}", ms(s.p50), ms(s.p99), ms(s.max));
        let totals: Vec<u64> = measured.iter().map(|t| micros(Self::total(t))).collect();
        let _ = writeln!(
            out,
            "  - Append transactions in the window: {}. Phases (p50 / p99 / max): queue (oldest batch) {}; data-writer wait {}; Yjs SQL {}; commit {}; pick-up to return {}.",
            measured.len(),
            line(stats(|p| p.0)),
            line(stats(|p| p.1)),
            line(stats(|p| p.2)),
            line(stats(|p| p.3)),
            line(Stats::of(&totals))
        );
        let _ = writeln!(out, "  - Room lock wait per typing batch (in the window): {}.", self.lock_waits.line());
        let checkpoints = &self.wal_events.checkpoints;
        let in_window: Vec<&WalCheckpoint> = checkpoints.iter().filter(|c| c.started >= self.origin).collect();
        let took: Vec<u64> = in_window.iter().map(|c| micros(c.took)).collect();
        let busy = checkpoints.iter().filter(|c| c.result.is_none()).count();
        let _ = writeln!(
            out,
            "  - WAL ({}, at {} frames): {} commits seen, largest WAL {} frames; {} checkpoints in all, {} in the window ({}), {busy} gave an error or busy.",
            self.checkpointer,
            self.autocheckpoint,
            self.wal_events.commits,
            self.wal_events.largest_pages,
            checkpoints.len(),
            in_window.len(),
            Stats::of(&took).line()
        );
        let mut longest: Vec<&WalCheckpoint> = checkpoints.iter().collect();
        longest.sort_by_key(|c| std::cmp::Reverse(c.took));
        for c in longest.iter().take(5) {
            let result = c.result.map_or("error".into(), |(log, done)| format!("log {log}, checkpointed {done}"));
            let _ =
                writeln!(out, "    - checkpoint at {}: {} ({} frames; {}; {result})", self.at(c.started), dur_ms(c.took), c.pages, c.who());
        }
        if let Some(c) = self.compaction {
            let _ = writeln!(
                out,
                "  - Compaction job on the Yjs writer task: start {}, room lock after {}, encode {}, commit {} (end {}).",
                self.at(c.job_started),
                dur_ms(c.locked.saturating_duration_since(c.job_started)),
                dur_ms(c.encoded.saturating_duration_since(c.locked)),
                dur_ms(c.committed.saturating_duration_since(c.encoded)),
                self.at(c.committed)
            );
        }
        let mut slow: Vec<&Transaction> = measured.clone();
        slow.sort_by_key(|t| std::cmp::Reverse(Self::total(t)));
        let _ = writeln!(out, "  - The {LIST} longest append transactions (pick-up to return) and what ran then:");
        for t in slow.iter().take(LIST) {
            let end = t.picked + Self::total(t);
            let _ = writeln!(out, "    - {} {}; {}", dur_ms(Self::total(t)), self.transaction_line(t), self.context(t.picked, end));
        }
        let mut appends: Vec<&Append> = self.appends.iter().collect();
        appends.sort_by_key(|a| std::cmp::Reverse(a.latency));
        // One line per stall: an append whose wait overlaps the wait of a larger one listed before is the same stall.
        let span = |a: &Append| (a.arrived, a.arrived + Duration::from_micros(a.latency));
        let mut stalls: Vec<(&Append, usize)> = Vec::new();
        for a in &appends {
            let (from, to) = span(a);
            match stalls.iter_mut().find(|(b, _)| {
                let (start, end) = span(b);
                overlaps(start, end, from, to)
            }) {
                Some((_, count)) => *count += 1,
                None => stalls.push((a, 1)),
            }
        }
        let _ = writeln!(
            out,
            "  - The {LIST} largest stalls (an append latency from the arrival; the count of kept appends that waited in the same stall) and what ran then:"
        );
        for (a, count) in stalls.iter().take(LIST) {
            let end = a.arrived + Duration::from_micros(a.latency);
            let longest = self
                .transactions
                .iter()
                .filter(|t| overlaps(t.picked, t.picked + Self::total(t), a.arrived, end))
                .max_by_key(|t| Self::total(t));
            let writer = longest.map_or("no append transaction".into(), |t| {
                format!("longest transaction then {} ({})", dur_ms(Self::total(t)), self.transaction_line(t))
            });
            let _ = writeln!(
                out,
                "    - {} at {} ({count} appends): room lock wait {}; {writer}; {}",
                ms(a.latency),
                self.at(a.arrived),
                ms(a.lock_wait),
                self.context(a.arrived, end)
            );
        }
        let host: Vec<String> = self
            .samples
            .windows(2)
            .filter_map(|w| match (w[0].at, w[0].pressure, w[1].pressure) {
                (Some(at), Some(p), Some(q)) => Some(format!(
                    "{}: {}/{}/{}/{}",
                    self.at(at).trim_end_matches(" s"),
                    q.cpu_some.saturating_sub(p.cpu_some) / 1000,
                    q.io_some.saturating_sub(p.io_some) / 1000,
                    q.io_full.saturating_sub(p.io_full) / 1000,
                    q.memory_some.saturating_sub(p.memory_some) / 1000
                )),
                _ => None,
            })
            .collect();
        if host.is_empty() {
            out.push_str("  - Host pressure each second: no /proc/pressure (not Linux, or PSI off).\n");
        } else {
            let _ = writeln!(
                out,
                "  - Host pressure each second (s from the window start: cpu some / io some / io full / memory some, ms of stall in that second): {}",
                host.join(" ")
            );
        }
        out
    }
}
