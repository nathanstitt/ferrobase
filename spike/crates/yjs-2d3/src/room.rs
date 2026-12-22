//! The room and the Yjs writer task of S2-S4 and S6, as prototypes of spec 11.2 and ruling 13.
//!
//! - A room is one document in memory behind one lock (checklist row 3). A batch is applied to the document under
//!   the lock and sent to the writer queue under the same lock, so the queue order of a document is its sequence
//!   order, and the room knows the sequence that its next batch gets (`seq`).
//! - The Yjs writer task is one thread: it takes every waiting batch of ALL documents and commits them in one append
//!   transaction (`store::append`), then answers each batch. A job of other work (a compaction) runs between two
//!   append transactions. The answer goes out only after the commit returned (checklist row 6).
//! - The latency of a batch is measured by the caller, from its arrival at the room (the call of `Room::send`, before
//!   the room lock) to the answer, so the lock wait (an encode or an apply of another task), the queue and the commit
//!   are in it. The writer also records the time of each append transaction (`WriterStats::commit_micros`).
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::Database;

use crate::engine::Engine;
use crate::store::{self, Appended, Batch};

pub type Reply = Result<Appended, String>;

pub enum Job {
    Append(Batch, mpsc::Sender<Reply>),
    /// Runs on the writer task between two append transactions.
    Run(Box<dyn FnOnce(&Database) + Send>),
    Stop,
}

/// The counts of the writer task.
#[derive(Debug, Clone, Default)]
pub struct WriterStats {
    /// The time of each append transaction (the `store::append` call on the writer thread), in microseconds.
    pub commit_micros: Vec<u64>,
    pub transactions: u64,
    pub batches: u64,
    pub largest_transaction: usize,
    pub failed_transactions: u64,
    /// The longest append transaction (the call of `store::append`, from the send to the writer thread to its answer).
    pub longest_transaction: Duration,
    /// Append transactions that took more than 50 ms.
    pub transactions_over_50_ms: u64,
}

pub struct YjsWriter {
    sender: mpsc::Sender<Job>,
    handle: Option<std::thread::JoinHandle<WriterStats>>,
}

impl YjsWriter {
    pub fn start(db: Arc<Database>) -> Result<YjsWriter, String> {
        let (sender, jobs) = mpsc::channel::<Job>();
        let handle = ferrobase_spawn::thread("yjs-writer")
            .spawn(move || writer_loop(&db, &jobs))
            .map_err(|e| format!("start the writer task: {}", e.kind()))?;
        Ok(YjsWriter { sender, handle: Some(handle) })
    }

    pub fn sender(&self) -> mpsc::Sender<Job> {
        self.sender.clone()
    }

    /// Stops the task after the jobs that wait, and gives its counts.
    pub fn stop(mut self) -> Result<WriterStats, String> {
        let _ = self.sender.send(Job::Stop);
        let handle = self.handle.take().ok_or("the writer task is gone")?;
        handle.join().map_err(|_| "the writer task panicked".to_string())
    }
}

fn writer_loop(db: &Database, jobs: &mpsc::Receiver<Job>) -> WriterStats {
    let mut stats = WriterStats::default();
    let mut queue: VecDeque<Job> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match jobs.recv() {
                Ok(job) => queue.push_back(job),
                Err(_) => return stats,
            }
        }
        while let Ok(job) = jobs.try_recv() {
            queue.push_back(job);
        }
        match queue.pop_front() {
            Some(Job::Append(batch, reply)) => {
                let mut batches = vec![batch];
                let mut replies = vec![reply];
                while matches!(queue.front(), Some(Job::Append(..))) {
                    if let Some(Job::Append(batch, reply)) = queue.pop_front() {
                        batches.push(batch);
                        replies.push(reply);
                    }
                }
                stats.transactions += 1;
                stats.batches += batches.len() as u64;
                stats.largest_transaction = stats.largest_transaction.max(batches.len());
                let started = Instant::now();
                let appended = store::append(db, batches, None);
                let took = started.elapsed();
                stats.longest_transaction = stats.longest_transaction.max(took);
                stats.commit_micros.push(u64::try_from(took.as_micros()).unwrap_or(u64::MAX));
                stats.transactions_over_50_ms += u64::from(took > Duration::from_millis(50));
                match appended {
                    Ok(results) => {
                        for (reply, result) in replies.into_iter().zip(results) {
                            let _ = reply.send(Ok(result));
                        }
                    }
                    Err(error) => {
                        stats.failed_transactions += 1;
                        for reply in replies {
                            let _ = reply.send(Err(error.clone()));
                        }
                    }
                }
            }
            Some(Job::Run(work)) => work(db),
            Some(Job::Stop) => {
                // The jobs that wait still get their answer (the callers stop sending before the stop).
                if queue.is_empty() {
                    return stats;
                }
                queue.push_back(Job::Stop);
            }
            None => {}
        }
    }
}

/// An engine whose document can be in a room that tasks share.
pub trait RoomEngine: Engine + Send + 'static {}

impl<E: Engine + Send + 'static> RoomEngine for E {}

pub struct RoomState<E> {
    pub doc: E,
    /// The sequence of the last batch sent to the writer.
    pub seq: i64,
}

pub struct Room<E> {
    pub id: String,
    pub state: Mutex<RoomState<E>>,
}

impl<E: Engine> Room<E> {
    pub fn new(id: &str, doc: E, seq: i64) -> Room<E> {
        Room { id: id.to_string(), state: Mutex::new(RoomState { doc, seq }) }
    }

    pub fn lock(&self) -> Result<std::sync::MutexGuard<'_, RoomState<E>>, String> {
        self.state.lock().map_err(|_| "a room lock is poisoned".to_string())
    }

    /// Applies `update` under the room lock and sends it to the writer under the same lock (`expect_seq`: the room's
    /// sequence, when `with_expect`). Returns the receiver of the answer.
    pub fn send(&self, writer: &mpsc::Sender<Job>, update: Vec<u8>, with_expect: bool) -> Result<mpsc::Receiver<Reply>, String> {
        let mut state = self.lock()?;
        state.doc.apply(&update).map_err(|e| format!("room apply: {}", e.code()))?;
        let expect_seq = with_expect.then_some(state.seq);
        state.seq += 1;
        let (reply, answer) = mpsc::channel();
        writer
            .send(Job::Append(Batch { document: self.id.clone(), data: update, expect_seq }, reply))
            .map_err(|_| "the writer task is gone".to_string())?;
        Ok(answer)
    }

    /// [`Room::send`] and the wait for the answer.
    pub fn submit(&self, writer: &mpsc::Sender<Job>, update: Vec<u8>) -> Reply {
        let answer = self.send(writer, update, false)?;
        answer.recv().map_err(|_| "the writer task dropped the batch".to_string())?
    }
}

/// Sends a batch straight to the writer, with no room apply (the stale twin of S3: the transaction alone must refuse
/// it).
pub fn submit_raw(writer: &mpsc::Sender<Job>, batch: Batch) -> Reply {
    let (reply, answer) = mpsc::channel();
    writer.send(Job::Append(batch, reply)).map_err(|_| "the writer task is gone".to_string())?;
    answer.recv().map_err(|_| "the writer task dropped the batch".to_string())?
}
