//! S5 admission timings. Only the measured clients install ACTIVE. The SQLite
//! writer receives its probe with the job because it runs on a separate thread.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

tokio::task_local! {
    pub(super) static ACTIVE: Arc<Measurements>;
    pub(super) static REPORT_CONFIG: bool;
}

#[derive(Default)]
pub(super) struct Measurements(Mutex<BTreeMap<&'static str, Vec<Sample>>>);

struct Sample {
    start: Instant,
    pending: Option<Instant>,
    end: Instant,
}

pub(super) struct Timer {
    metrics: Arc<Measurements>,
    phase: &'static str,
    start: Instant,
    pending: Option<Instant>,
}

impl Drop for Timer {
    fn drop(&mut self) {
        let sample = Sample {
            start: self.start,
            pending: self.pending,
            end: Instant::now(),
        };
        self.metrics
            .0
            .lock()
            .unwrap()
            .entry(self.phase)
            .or_default()
            .push(sample);
    }
}

pub(super) fn start(phase: &'static str) -> Option<Timer> {
    ACTIVE.try_with(|metrics| metrics.timer(phase)).ok()
}

impl Measurements {
    fn timer(self: &Arc<Self>, phase: &'static str) -> Timer {
        Timer {
            metrics: self.clone(),
            phase,
            start: Instant::now(),
            pending: None,
        }
    }

    pub(super) fn report(&self, backend: &str, clients: usize, hot: bool, steps: usize) {
        let phases = self.0.lock().unwrap();
        let expected: &[&str] = match backend {
            "file" => &["file_mutex"],
            "sqlite" => &["sqlite_writer_dispatch", "sqlite_begin_immediate"],
            "postgres" => &[
                "pg_pool_permit",
                "pg_epoch_for_share",
                "pg_session_for_share",
                "pg_inbox_for_update",
                "pg_put_content_total",
                "pg_head_update",
                "pg_message_insert",
            ],
            _ => panic!("missing timing expectations for {backend}"),
        };
        assert_eq!(phases.len(), expected.len());
        for &phase in expected {
            let samples = &phases[phase];
            assert_eq!(samples.len(), clients * steps, "{phase} timing coverage");
            let peak = peak_depth(samples.iter().map(|s| (s.start, s.end)));
            assert!(peak <= clients);
            let timing = percentiles(samples.iter().map(|s| (s.end - s.start).as_nanos()));
            let detail = match phase {
                "file_mutex" | "pg_pool_permit" | "sqlite_writer_dispatch" => {
                    let waits: Vec<_> = samples
                        .iter()
                        .filter_map(|s| s.pending.map(|t| (t, s.end)))
                        .collect();
                    let depth = peak_depth(waits.iter().copied());
                    let wait_ns =
                        percentiles(waits.iter().map(|&(from, to)| (to - from).as_nanos()));
                    format!(
                        "pending_samples={} peak_pending={depth} pending_p50_p95_p99_max_ns={wait_ns:?}",
                        waits.len()
                    )
                }
                // These are client-side calls, including driver and scheduling overhead.
                // A concurrent call need not be waiting on a database lock.
                "pg_put_content_total" => "scope=multi_statement_call".into(),
                _ => "scope=statement_roundtrip server_lock_wait=unmeasured".into(),
            };
            eprintln!(
                "[S5] backend={backend} hot={hot} clients={clients} phase={phase} samples={} peak_in_flight={peak} p50_p95_p99_max_ns={timing:?} {detail}",
                samples.len()
            );
        }
    }
}

// Count overlapping half-open intervals offline, avoiding contention counters
// in the benchmark itself. Equal timestamps retire before the next arrival.
fn peak_depth(intervals: impl Iterator<Item = (Instant, Instant)>) -> usize {
    let mut edges = Vec::new();
    for (start, end) in intervals {
        if start < end {
            edges.push((start, 1isize));
            edges.push((end, -1));
        }
    }
    edges.sort_unstable();
    let (mut depth, mut peak) = (0, 0);
    for (_, delta) in edges {
        depth += delta;
        peak = peak.max(depth);
    }
    assert_eq!(depth, 0);
    peak as usize
}

fn percentiles(times: impl Iterator<Item = u128>) -> [u128; 4] {
    let mut ns: Vec<_> = times.collect();
    if ns.is_empty() {
        return [0; 4];
    }
    ns.sort_unstable();
    [50, 95, 99, 100].map(|p| ns[(ns.len() * p).div_ceil(100) - 1])
}

#[cfg(feature = "storage-file")]
pub(super) fn file_lock<'a, T>(
    mutex: &'a Mutex<T>,
    lock: impl FnOnce() -> std::sync::MutexGuard<'a, T>,
) -> std::sync::MutexGuard<'a, T> {
    let Some(mut timer) = start("file_mutex") else {
        return lock();
    };
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            timer.pending = Some(Instant::now());
            lock()
        }
    }
}

#[cfg(feature = "storage-postgres")]
pub(super) async fn pool_permit<F: Future>(acquire: F) -> F::Output {
    let Some(mut timer) = start("pg_pool_permit") else {
        return acquire.await;
    };
    let mut acquire = std::pin::pin!(acquire);
    std::future::poll_fn(|cx| {
        let poll = acquire.as_mut().poll(cx);
        if poll.is_pending() {
            timer.pending.get_or_insert_with(Instant::now);
        }
        poll
    })
    .await
}

// A dispatch spans submission through writer entry. Count only successful
// sends still outstanding at writer entry as observed queue waiters. Immediate
// handoff can reach the writer before try_send returns and has no such interval.
#[cfg(feature = "storage-sqlite")]
pub(super) fn sqlite_dispatch() -> (impl FnOnce(), impl FnOnce() -> Option<Timer>) {
    let dispatch = start("sqlite_writer_dispatch");
    let sent = dispatch
        .as_ref()
        .map(|_| Arc::new(std::sync::OnceLock::new()));
    let receipt = sent.clone();
    let on_sent = move || {
        if let Some(receipt) = receipt {
            let _ = receipt.set(Instant::now());
        }
    };
    let on_writer_entry = move || {
        let mut dispatch = dispatch?;
        dispatch.pending = sent?.get().copied();
        let metrics = dispatch.metrics.clone();
        drop(dispatch);
        Some(metrics.timer("sqlite_begin_immediate"))
    };
    (on_sent, on_writer_entry)
}

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
pub(super) fn report_config() -> bool {
    REPORT_CONFIG.try_with(|enabled| *enabled).unwrap_or(false)
}

// The first fixture's init_agent uses the real writer outside the timed load.
// Only allowlisted engine settings are read. Never print a DSN or a schema.
#[cfg(feature = "storage-sqlite")]
pub(super) fn sqlite_config(conn: &rusqlite::Connection, queue_cap: usize) {
    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    let pragma = |name| {
        conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let (sync, fk, timeout) = (
        pragma("synchronous"),
        pragma("foreign_keys"),
        pragma("busy_timeout"),
    );
    eprintln!(
        "[S5] backend=sqlite sqlite_version={} writer_queue_cap={queue_cap} journal_mode={journal} synchronous={sync} foreign_keys={fk} busy_timeout_ms={timeout}",
        rusqlite::version()
    );
    assert_eq!((journal.as_str(), sync, fk), ("wal", 2, 1));
}

#[cfg(feature = "storage-postgres")]
pub(super) async fn postgres_config(client: &tokio_postgres::Client, timeout: std::time::Duration) {
    let row = client
        .query_one(
            "SELECT current_setting('server_version_num'), current_setting('synchronous_commit'),
                current_setting('fsync'), current_setting('transaction_isolation'),
                current_setting('lock_timeout'), current_setting('statement_timeout')",
            &[],
        )
        .await
        .unwrap();
    eprintln!(
        "[S5] backend=postgres server_version_num={} synchronous_commit={} fsync={} transaction_isolation={:?} lock_timeout={} statement_timeout={} acquire_timeout_ms={}",
        row.get::<_, &str>(0),
        row.get::<_, &str>(1),
        row.get::<_, &str>(2),
        row.get::<_, &str>(3),
        row.get::<_, &str>(4),
        row.get::<_, &str>(5),
        timeout.as_millis()
    );
}
