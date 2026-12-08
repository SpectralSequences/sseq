//! Batches writes into periodic transactions, and lets reads see writes not yet committed.

use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use super::{
    exec::{SqlExec, Stmt},
    rows::{Cell, Key},
};

/// Commit at least this often. Longer intervals mean fewer commits (each costs a sync on the
/// filesystem) but more recomputation after a crash.
const COMMIT_INTERVAL: Duration = Duration::from_secs(2);

/// Commit once this many payload bytes are queued, whatever the interval.
const COMMIT_BYTES: usize = 16 << 20;

/// Writers block while this many payload bytes are queued. Bounds memory when the database is
/// slower than the computation.
const MAX_QUEUED_BYTES: usize = 256 << 20;

/// The pending state of one row, as reads should see it.
#[derive(Debug, Clone)]
pub enum Pending {
    Put(Cell),
    Deleted,
}

/// A group of statements that must commit together, and the rows it changes.
struct Group {
    seq: u64,
    stmts: Vec<Stmt>,
    keys: Vec<Key>,
    bytes: usize,
}

/// The queue, guarded by [`Shared::state`].
#[derive(Default)]
struct State {
    groups: Vec<Group>,
    bytes: usize,
    /// The latest pending change to each row, tagged with the sequence number of its group.
    overlay: HashMap<Key, (u64, Pending)>,
    next_seq: u64,
    /// Every group with a smaller sequence number is committed.
    committed: u64,
    oldest: Option<Instant>,
    flush_requested: bool,
    shutdown: bool,
    error: Option<String>,
}

/// What a [`WriteQueue`] shares with its committer thread.
struct Shared {
    exec: Arc<dyn SqlExec>,
    state: Mutex<State>,
    /// Signalled when there is work for the committer.
    work: Condvar,
    /// Signalled after each commit attempt.
    done: Condvar,
}

/// The per-process write queue of one save database.
pub struct WriteQueue {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl WriteQueue {
    /// Start the committer thread for `exec`.
    pub fn new(exec: Arc<dyn SqlExec>) -> Self {
        let shared = Arc::new(Shared {
            exec,
            state: Mutex::new(State {
                next_seq: 1,
                committed: 1,
                ..Default::default()
            }),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("save-commit".into())
                .spawn(move || commit_loop(&shared))
                .expect("Failed to spawn the save commit thread")
        };
        Self {
            shared,
            thread: Some(thread),
        }
    }

    /// Queue statements that commit together, recording the row changes reads should see
    /// meanwhile.
    pub fn enqueue(&self, stmts: Vec<Stmt>, changes: Vec<(Key, Pending)>) -> anyhow::Result<()> {
        let bytes = stmts.iter().map(Stmt::size).sum();
        let mut state = self.shared.state.lock().unwrap();
        while state.bytes > MAX_QUEUED_BYTES && state.error.is_none() {
            state.flush_requested = true;
            self.shared.work.notify_one();
            state = self.shared.done.wait(state).unwrap();
        }
        if let Some(e) = &state.error {
            anyhow::bail!("An earlier save write failed: {e}");
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let keys = changes.iter().map(|(k, _)| *k).collect();
        for (key, pending) in changes {
            state.overlay.insert(key, (seq, pending));
        }
        state.groups.push(Group {
            seq,
            stmts,
            keys,
            bytes,
        });
        state.bytes += bytes;
        state.oldest.get_or_insert_with(Instant::now);
        if state.bytes >= COMMIT_BYTES {
            self.shared.work.notify_one();
        }
        Ok(())
    }

    /// The pending change to `key`, if any.
    pub fn pending(&self, key: &Key) -> Option<Pending> {
        let state = self.shared.state.lock().unwrap();
        state.overlay.get(key).map(|(_, p)| p.clone())
    }

    /// The pending changes to the rows of `key`'s bidegree, by `idx`.
    ///
    /// Scans the whole overlay, which stays small because it is drained at every commit.
    pub fn pending_bidegree(&self, key: &Key) -> Vec<(i32, Pending)> {
        let state = self.shared.state.lock().unwrap();
        state
            .overlay
            .iter()
            .filter(|(k, _)| {
                k.tab == key.tab
                    && k.owner == key.owner
                    && k.sub == key.sub
                    && k.n == key.n
                    && k.s == key.s
            })
            .map(|(k, (_, p))| (k.idx, p.clone()))
            .collect()
    }

    /// Block until everything queued so far is committed.
    pub fn flush(&self) -> anyhow::Result<()> {
        let mut state = self.shared.state.lock().unwrap();
        let target = state.next_seq;
        while state.committed < target && state.error.is_none() {
            state.flush_requested = true;
            self.shared.work.notify_one();
            state = self.shared.done.wait(state).unwrap();
        }
        match &state.error {
            Some(e) => anyhow::bail!("A save write failed: {e}"),
            None => Ok(()),
        }
    }
}

impl Drop for WriteQueue {
    fn drop(&mut self) {
        if let Err(e) = self.flush() {
            tracing::error!("Unsaved data lost: {e}");
        }
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.work.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The committer thread: commit every queued group in one transaction whenever the oldest is
/// [`COMMIT_INTERVAL`] old, [`COMMIT_BYTES`] are queued, or a flush or shutdown asks.
fn commit_loop(shared: &Shared) {
    loop {
        let groups = {
            let mut state = shared.state.lock().unwrap();
            loop {
                if state.shutdown && state.groups.is_empty() {
                    return;
                }
                let due = state.oldest.is_some_and(|t| t.elapsed() >= COMMIT_INTERVAL);
                if !state.groups.is_empty()
                    && (due
                        || state.flush_requested
                        || state.shutdown
                        || state.bytes >= COMMIT_BYTES)
                {
                    break;
                }
                let wait = state.oldest.map_or(COMMIT_INTERVAL, |t| {
                    COMMIT_INTERVAL.saturating_sub(t.elapsed())
                });
                state = shared.work.wait_timeout(state, wait).unwrap().0;
            }
            state.flush_requested = false;
            state.oldest = None;
            std::mem::take(&mut state.groups)
        };

        let stmts: Vec<Stmt> = groups
            .iter()
            .flat_map(|g| g.stmts.iter().cloned())
            .collect();
        let result = shared.exec.batch(&stmts);

        let mut state = shared.state.lock().unwrap();
        match result {
            Ok(_) => {
                for g in &groups {
                    state.bytes -= g.bytes;
                    for key in &g.keys {
                        if state.overlay.get(key).is_some_and(|(seq, _)| *seq == g.seq) {
                            state.overlay.remove(key);
                        }
                    }
                }
                if let Some(g) = groups.last() {
                    state.committed = g.seq + 1;
                }
            }
            Err(e) => {
                // The rows stay in the overlay, so this process keeps seeing them; every later
                // write and flush reports the failure.
                tracing::error!("Save commit failed: {e:#}");
                state.error = Some(format!("{e:#}"));
                if state.shutdown {
                    shared.done.notify_all();
                    return;
                }
            }
        }
        shared.done.notify_all();
    }
}
