use super::{CAPACITY, Counters, DimensionMetrics, Event, RETENTION_MS};
use crate::config::Config;
use crate::storage::app::AppStorage;
use crate::storage::orchestrator::dashboard::AppDashboardStore;
use crate::storage::orchestrator::map_store_error;
use microcrab_session::Error;
use microcrab_storage::ir::{ContentDomain, StreamKey, StreamKind};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, SyncSender},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const QUEUE_SIZE: usize = 1024;
const WRITE_BATCH_SIZE: usize = 128;
const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);
const CANONICAL_USAGE_LEDGER: &str = "usage.jsonl";
const RELAY_WRITE_ATTEMPTS: usize = 3;
const RELAY_RETRY_DELAY: Duration = Duration::from_millis(10);

// Startup replay may encounter retained Usage facts older than the first
// Dashboard activation. Consume their sequence numbers without backfilling them.
fn projection_cutoff(now_ms: u64, observed_since_ms: u64) -> u64 {
    now_ms.saturating_sub(RETENTION_MS).max(observed_since_ms)
}

enum Command {
    Wake,
    Read(String, oneshot::Sender<Result<Snapshot, Error>>),
    #[cfg(feature = "storage-sqlite")]
    ReadAll(oneshot::Sender<Result<Snapshot, Error>>),
    BeforePurge(Vec<StreamKey>, oneshot::Sender<Result<(), Error>>),
    Close,
}

pub(super) struct Snapshot {
    pub rows: Vec<Event>,
    pub observed_since_ms: u64,
    pub capacity_reached: bool,
}

#[derive(Clone)]
pub(crate) struct Dashboard(Arc<Worker>);
// Preserve the previous combined command-channel and overflow capacity.
const RELAY_BACKLOG_CAP: usize = QUEUE_SIZE + 16_384;

#[derive(Default)]
struct Backlog {
    streams: BTreeSet<StreamKey>,
    relay: VecDeque<(String, Event)>,
    in_flight: usize,
    wake_queued: bool,
    closed: bool,
}

impl Backlog {
    // Caller holds the admission lock until the wake is visible. A full channel
    // already contains a command that will drain both queues before it replies.
    fn wake(&mut self, commands: &SyncSender<Command>) -> bool {
        if self.wake_queued {
            return true;
        }
        match commands.try_send(Command::Wake) {
            Ok(()) => self.wake_queued = true,
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
        }
        true
    }

    fn admit(&mut self, commands: &SyncSender<Command>, owner: String, event: Event) -> bool {
        if self.closed || self.relay.len() + self.in_flight >= RELAY_BACKLOG_CAP {
            return false;
        }
        if !self.wake(commands) {
            return false;
        }
        self.relay.push_back((owner, event));
        true
    }
}

struct Worker {
    commands: SyncSender<Command>,
    pending: Arc<Mutex<Backlog>>,
    dropped_relay_events: std::sync::atomic::AtomicU64,
    stop: Mutex<Stop>,
}

struct Stop {
    join: Option<JoinHandle<Result<(), Error>>>,
    failure: Option<String>,
}

// Process at most the events present on entry. In-flight events keep their
// slots until the transaction succeeds, even while new producers fill the queue.
fn drain_relay(
    pending: &Mutex<Backlog>,
    mut write: impl FnMut(&str, &[Event]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut remaining = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .relay
        .len();
    let mut result = Ok(());
    while remaining > 0 {
        let mut batch: BTreeMap<String, Vec<Event>> = BTreeMap::new();
        {
            let mut queue = pending.lock().unwrap_or_else(|e| e.into_inner());
            let count = remaining.min(WRITE_BATCH_SIZE);
            for (owner, event) in queue.relay.drain(..count) {
                batch.entry(owner).or_default().push(event);
            }
            queue.in_flight += count;
            remaining -= count;
        }
        for (owner, events) in batch {
            let written = write(&owner, &events);
            let mut queue = pending.lock().unwrap_or_else(|e| e.into_inner());
            queue.in_flight -= events.len();
            if let Err(error) = written {
                queue
                    .relay
                    .extend(events.into_iter().map(|ev| (owner.clone(), ev)));
                result = result.and(Err(error));
            }
        }
    }
    result
}

fn drain_relay_with_retries(
    pending: &Mutex<Backlog>,
    mut write: impl FnMut(&str, &[Event]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut last_error = None;
    for attempt in 0..RELAY_WRITE_ATTEMPTS {
        match drain_relay(pending, &mut write) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < RELAY_WRITE_ATTEMPTS {
                    tracing::warn!(
                        attempt = attempt + 1,
                        "Dashboard relay drain failed, retrying"
                    );
                    std::thread::sleep(RELAY_RETRY_DELAY * (attempt as u32 + 1));
                }
            }
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Err(Error::audit("Dashboard relay drain retry did not run")),
    }
}

async fn write_relay(
    store: &AppDashboardStore,
    owner: &str,
    events: &[Event],
    cutoff: u64,
) -> Result<(), Error> {
    let mut rows = Vec::with_capacity(events.len());
    for ev in events {
        if ev.source != super::Source::Relay {
            return Err(Error::audit(
                "Session metrics require a durable Usage stream",
            ));
        }
        let origin = ev
            .request_id
            .clone()
            .unwrap_or_else(|| ev.event_id.to_string());
        rows.push(AppDashboardStore::build_row(
            owner,
            "relay",
            &origin,
            ev.ts_ms,
            None,
            ev.source_id.clone(),
            serde_json::to_vec(ev)?,
            RETENTION_MS,
        ));
    }
    store.record_batch(owner, rows, cutoff, CAPACITY).await?;
    Ok(())
}

async fn project_stream(
    store: &AppDashboardStore,
    key: &StreamKey,
    cutoff: u64,
) -> Result<(), Error> {
    let backend = store.storage().backend();
    // Bound each drain to the observed head so hot streams cannot starve reads.
    let Some(head) = microcrab_storage::ir::StreamPort::get_head(&**backend, key)
        .await
        .map_err(map_store_error)?
    else {
        // The session may have been retired between notification and projection.
        return Ok(());
    };
    let domain = ContentDomain::Session {
        owner: key.owner.clone(),
        session_id: key.session_id.clone(),
    };
    let dash_owner = super::owner_key(&key.owner);
    let mut expected = head.dashboard_through;
    if expected.is_some_and(|through| through > head.seq) {
        return Err(Error::audit(
            "Dashboard usage watermark exceeds the stream head",
        ));
    }
    while expected.unwrap_or(0) < head.seq {
        let after = expected.unwrap_or(0);
        let limit = (head.seq - after).min(WRITE_BATCH_SIZE as u64) as usize;
        let batch: Vec<_> = backend
            .read_events(key, after, limit)
            .await
            .map_err(map_store_error)?
            .into_iter()
            .filter(|ev| ev.seq <= head.seq)
            .collect();
        let next = batch
            .last()
            .filter(|ev| ev.seq > after)
            .ok_or_else(|| Error::audit("Dashboard usage interval is incomplete"))?
            .seq;
        let mut rows = Vec::with_capacity(batch.len());
        for ev in batch {
            let Some(metrics) = ev.metrics_bytes else {
                continue;
            };
            let dims: DimensionMetrics = serde_json::from_slice(&metrics).map_err(|e| {
                Error::audit_with_private("Dashboard usage metrics are malformed", e.to_string())
            })?;
            let body = backend
                .get_bytes(&domain, ev.body)
                .await
                .map_err(map_store_error)?
                .ok_or_else(|| Error::audit("Dashboard usage body is missing"))?;
            let usage: microcrab_protocol::Usage = serde_json::from_slice(&body).map_err(|e| {
                Error::audit_with_private("Dashboard usage body is malformed", e.to_string())
            })?;
            let event = dims.into_event(Some(Counters::from(&usage)));
            if event.source != super::Source::Session || event.source_id != key.session_id {
                return Err(Error::audit(
                    "Dashboard usage source does not match its session",
                ));
            }
            let bytes = serde_json::to_vec(&event)?;
            rows.push(AppDashboardStore::build_row(
                &dash_owner,
                "session",
                &ev.origin,
                event.ts_ms,
                Some(key.session_id.clone()),
                event.source_id,
                bytes,
                RETENTION_MS,
            ));
        }
        store
            .project_usage_batch(key, expected, next, rows, cutoff, CAPACITY)
            .await?;
        expected = Some(next);
    }
    Ok(())
}

async fn drain_usage(
    store: &AppDashboardStore,
    pending: &Mutex<Backlog>,
    cutoff: u64,
    discover: bool,
) -> Result<(), Error> {
    let mut keys = std::mem::take(&mut pending.lock().unwrap_or_else(|e| e.into_inner()).streams);
    let mut result = Ok(());
    // Discovery is repeated on startup, maintenance and shutdown. A failed scan,
    // an unprojectable page, or hitting the work bound must never certify success.
    for page in 0..=64 {
        for key in std::mem::take(&mut keys) {
            if let Err(error) = project_stream(store, &key, cutoff).await {
                pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .streams
                    .insert(key);
                result = result.and(Err(error));
            }
        }
        if !discover || (page > 0 && result.is_err()) {
            return result;
        }
        keys.extend(
            store
                .storage()
                .backend()
                .list_lagging_usage_streams(256)
                .await
                .map_err(map_store_error)?,
        );
        if keys.is_empty() {
            return result;
        }
    }
    Err(Error::audit("Dashboard usage projection backlog remains"))
}

fn drain(
    store: &AppDashboardStore,
    rt: &tokio::runtime::Handle,
    pending: &Mutex<Backlog>,
    cutoff: u64,
    discover: bool,
) -> Result<(), Error> {
    let relay = drain_relay_with_retries(pending, |owner, events| {
        rt.block_on(write_relay(store, owner, events, cutoff))
    });
    // Preserve progress on one source even if the other is temporarily down.
    let usage = rt.block_on(drain_usage(store, pending, cutoff, discover));
    relay.and(usage)
}

impl Dashboard {
    /// Open Dashboard projection backed by the single authoritative `AppStorage` instance.
    pub(in crate::manager) async fn open_with_storage(storage: AppStorage) -> Result<Self, Error> {
        let store = AppDashboardStore::new(storage);
        let now_ms = super::super::now();
        let observed_since_ms = store.activation_since_ms(now_ms).await?;
        store
            .prune(projection_cutoff(now_ms, observed_since_ms))
            .await?;
        let rt = tokio::runtime::Handle::current();
        let (commands, receiver) = mpsc::sync_channel(QUEUE_SIZE);
        let pending = Arc::new(Mutex::new(Backlog::default()));
        let worker_pending = pending.clone();
        let join = std::thread::Builder::new()
            .name("microcrab-dashboard".into())
            .spawn(move || {
                let mut prune_at = Instant::now() + PRUNE_INTERVAL;
                let mut scan_at = Instant::now();
                loop {
                    let now = Instant::now();
                    let command = if now >= scan_at || now >= prune_at {
                        None
                    } else {
                        match receiver.recv_timeout(scan_at.min(prune_at).saturating_duration_since(now)) {
                            Ok(command) => Some(command),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Command::Close),
                        }
                    };
                    let cutoff = projection_cutoff(super::super::now(), observed_since_ms);
                    if matches!(&command, Some(Command::Close)) {
                        for attempt in 1..=3 {
                            match drain(&store, &rt, &worker_pending, cutoff, true) {
                                Err(err) if attempt < 3 => tracing::warn!(error = %err, attempt, "Dashboard drain failed, retrying"),
                                result => return result,
                            }
                        }
                    }
                    if matches!(&command, Some(Command::Wake)) {
                        worker_pending.lock().unwrap_or_else(|e| e.into_inner()).wake_queued = false;
                    }
                    let discover = command.is_none();
                    let drain_result = drain(&store, &rt, &worker_pending, cutoff, discover);
                    if let Err(err) = &drain_result {
                        tracing::warn!(error = %err, "Dashboard projection incomplete, retrying");
                        let retry = Instant::now() + Duration::from_secs(1);
                        scan_at = if discover { retry } else { scan_at.min(retry) };
                    } else if discover {
                        scan_at = Instant::now() + PRUNE_INTERVAL;
                    }
                    if Instant::now() >= prune_at {
                        if let Err(err) = rt.block_on(store.prune(cutoff)) {
                            tracing::warn!(error = %err, "Dashboard retention cleanup failed");
                        }
                        prune_at = Instant::now() + PRUNE_INTERVAL;
                    }
                    if let Some(Command::BeforePurge(keys, reply)) = command {
                        // Serialize with notifications and startup recovery. Only the
                        // retiring tree's own failures may prevent its deletion.
                        let result = rt.block_on(async {
                            for key in keys {
                                project_stream(&store, &key, cutoff).await?;
                            }
                            Ok(())
                        });
                        let _ = reply.send(result);
                        continue;
                    }
                    match command {
                        Some(Command::Read(owner, reply)) => {
                            let result = drain_result
                                .and_then(|()| rt.block_on(store.read(&owner, cutoff, CAPACITY)))
                                .and_then(|raw_rows| {
                                    let mut events = Vec::with_capacity(raw_rows.len());
                                    for r in raw_rows {
                                        events.push(serde_json::from_slice::<Event>(&r.metrics_bytes)?);
                                    }
                                    Ok(Snapshot {
                                        capacity_reached: events.len() >= CAPACITY,
                                        rows: events,
                                        observed_since_ms,
                                    })
                                });
                            let _ = reply.send(result);
                        }
                        #[cfg(feature = "storage-sqlite")]
                        Some(Command::ReadAll(reply)) => {
                            let result = drain_result
                                .and_then(|()| rt.block_on(store.read_all(cutoff, CAPACITY)))
                                .and_then(|raw_rows| {
                                    let mut events = Vec::with_capacity(raw_rows.len());
                                    for r in raw_rows {
                                        let mut ev =
                                            serde_json::from_slice::<Event>(&r.metrics_bytes)?;
                                        ev.source_id.clear();
                                        ev.source_label = None;
                                        ev.request_id = None;
                                        events.push(ev);
                                    }
                                    Ok(Snapshot {
                                        capacity_reached: events.len() >= CAPACITY,
                                        rows: events,
                                        observed_since_ms,
                                    })
                                });
                            let _ = reply.send(result);
                        }
                        _ => {}
                    }
                }
            })?;
        Ok(Self(Arc::new(Worker {
            commands,
            pending,
            dropped_relay_events: std::sync::atomic::AtomicU64::new(0),
            stop: Mutex::new(Stop {
                join: Some(join),
                failure: None,
            }),
        })))
    }

    /// A missed wake must not turn hard deletion into permanent loss of usage.
    pub(in crate::manager) async fn project_before_purge(
        &self,
        keys: Vec<StreamKey>,
    ) -> Result<(), Error> {
        if keys.is_empty() {
            return Ok(());
        }
        let (reply, response) = oneshot::channel();
        self.0
            .commands
            .try_send(Command::BeforePurge(keys, reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::Busy,
                mpsc::TrySendError::Disconnected(_) => {
                    Error::audit("Dashboard projection worker unavailable")
                }
            })?;
        response
            .await
            .map_err(|_| Error::audit("Dashboard pre-purge projection was not acknowledged"))?
    }

    /// Record a canonical `"usage.jsonl"` stream as needing durable watermark projection.
    /// Never drops work even when the wake channel is saturated.
    pub(in crate::manager) fn notify_usage_stream(&self, owner: &str, session_id: &str) {
        let key = StreamKey {
            owner: owner.to_owned(),
            session_id: session_id.to_owned(),
            kind: StreamKind::Usage,
            ledger: CANONICAL_USAGE_LEDGER.to_owned(),
        };
        let mut pending = self.0.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.closed || !pending.wake(&self.0.commands) {
            tracing::warn!(
                "Dashboard worker stopped, committed usage will be rediscovered on startup"
            );
            return;
        }
        pending.streams.insert(key);
    }

    #[cfg(test)]
    pub(super) async fn open(config: &Config) -> Result<Self, Error> {
        let storage = crate::manager::open_app_storage(config).await?;
        Self::open_with_storage(storage).await
    }

    #[allow(dead_code)]
    pub(in crate::manager) async fn open_config(config: &Config) -> Result<Self, Error> {
        let storage = crate::manager::open_app_storage(config).await?;
        Self::open_with_storage(storage).await
    }

    /// Provider completion never waits for projection I/O or exposes private data
    /// in diagnostics. The read API calls out that collection is not authoritative.
    pub(super) fn record(&self, owner: String, event: Event) {
        let accepted = self
            .0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&self.0.commands, owner, event);
        if !accepted {
            let dropped = self
                .0
                .dropped_relay_events
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            tracing::warn!(
                dropped_total = dropped,
                "Dashboard event rejected because the projection queue is full or closed"
            );
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn dropped_relay_count(&self) -> u64 {
        self.0
            .dropped_relay_events
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) async fn snapshot(&self, owner: &str) -> Result<Snapshot, Error> {
        let (reply, response) = oneshot::channel();
        self.0
            .commands
            .try_send(Command::Read(super::owner_key(owner), reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::Busy,
                mpsc::TrySendError::Disconnected(_) => {
                    Error::audit("Dashboard projection worker unavailable")
                }
            })?;
        response
            .await
            .map_err(|_| Error::audit("Dashboard projection read was not acknowledged"))?
    }

    #[cfg(feature = "storage-sqlite")]
    pub(super) async fn snapshot_all(&self) -> Result<Snapshot, Error> {
        let (reply, response) = oneshot::channel();
        self.0
            .commands
            .try_send(Command::ReadAll(reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::Busy,
                mpsc::TrySendError::Disconnected(_) => {
                    Error::audit("Dashboard projection worker unavailable")
                }
            })?;
        response
            .await
            .map_err(|_| Error::audit("Dashboard aggregate read was not acknowledged"))?
    }

    pub(in crate::manager) async fn close(&self) -> Result<(), Error> {
        let worker = self.0.clone();
        tokio::task::spawn_blocking(move || {
            // All callers await the same join and observe the same final drain result.
            let mut stop = worker.stop.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(join) = stop.join.take() {
                worker
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .closed = true;
                let _ = worker.commands.send(Command::Close);
                let result = join
                    .join()
                    .unwrap_or_else(|_| Err(Error::audit("Dashboard projection worker panicked")));
                stop.failure = result.err().map(|err| err.to_string());
            }
            match &stop.failure {
                Some(reason) => Err(Error::audit_with_private(
                    "Dashboard final drain failed",
                    reason.clone(),
                )),
                None => Ok(()),
            }
        })
        .await
        .map_err(|error| {
            Error::audit_with_private("Dashboard projection stop failed", error.to_string())
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: u64) -> Event {
        Event {
            event_id: uuid::Uuid::from_u128(id as u128),
            ts_ms: id,
            request_id: Some(format!("request-{id}")),
            source: super::super::Source::Relay,
            source_id: "test-key".into(),
            source_label: None,
            provider_id: Some("provider".into()),
            model: Some("model".into()),
            protocol: None,
            outcome: super::super::Outcome::Accepted,
            status_code: Some(200),
            latency_ms: Some(1),
            ttft_ms: None,
            usage: None,
        }
    }

    #[test]
    fn failed_relay_batch_keeps_reserved_capacity_and_requeues_every_event() {
        let (commands, _receiver) = mpsc::sync_channel(1);
        let pending = Mutex::new(Backlog::default());
        {
            let mut queue = pending.lock().unwrap();
            for id in 0..RELAY_BACKLOG_CAP {
                assert!(queue.admit(&commands, "owner".into(), event(id as u64)));
            }
        }

        let failed = drain_relay(&pending, |_, events| {
            assert_eq!(events.len(), WRITE_BATCH_SIZE);
            // While the batch is in flight its reserved slots prevent producers
            // from consuming capacity needed for lossless failure requeue.
            assert!(!pending.lock().unwrap().admit(
                &commands,
                "owner".into(),
                event(RELAY_BACKLOG_CAP as u64),
            ));
            Err(Error::audit("simulated write failure"))
        });
        assert!(failed.is_err());
        {
            let queue = pending.lock().unwrap();
            assert_eq!(queue.relay.len(), RELAY_BACKLOG_CAP);
            assert_eq!(queue.in_flight, 0);
        }

        let mut acknowledged = Vec::new();
        drain_relay(&pending, |_, events| {
            acknowledged.extend(events.iter().map(|event| event.event_id.as_u128() as u64));
            Ok(())
        })
        .unwrap();
        acknowledged.sort_unstable();
        assert_eq!(
            acknowledged,
            (0..RELAY_BACKLOG_CAP as u64).collect::<Vec<_>>(),
            "every accepted event must be retried exactly once",
        );
        assert!(pending.lock().unwrap().relay.is_empty());
    }

    #[test]
    fn transient_relay_failure_retries_accepted_events_idempotently() {
        let (commands, _receiver) = mpsc::sync_channel(1);
        let pending = Mutex::new(Backlog::default());
        {
            let mut queue = pending.lock().unwrap();
            for id in 0..RELAY_BACKLOG_CAP {
                assert!(queue.admit(&commands, "owner".into(), event(id as u64)));
            }
        }

        let mut fail_once = true;
        let mut persisted = BTreeSet::new();
        let mut idempotent_replays = 0;
        drain_relay_with_retries(&pending, |_, events| {
            let ambiguous_failure = std::mem::replace(&mut fail_once, false);
            if ambiguous_failure {
                // A write can commit even when its acknowledgement is lost. The
                // stable event ID lets the backend safely absorb its retry.
                assert!(!pending.lock().unwrap().admit(
                    &commands,
                    "owner".into(),
                    event(RELAY_BACKLOG_CAP as u64),
                ));
            }
            for event in events {
                if !persisted.insert(event.event_id) {
                    idempotent_replays += 1;
                }
            }
            if ambiguous_failure {
                Err(Error::audit("simulated transient acknowledgement failure"))
            } else {
                Ok(())
            }
        })
        .unwrap();

        assert_eq!(persisted.len(), RELAY_BACKLOG_CAP);
        assert_eq!(idempotent_replays, WRITE_BATCH_SIZE);
        let queue = pending.lock().unwrap();
        assert!(queue.relay.is_empty());
        assert_eq!(queue.in_flight, 0);
    }

    #[test]
    fn relay_admission_after_close_is_counted_as_rejected() {
        let (commands, _receiver) = mpsc::sync_channel(1);
        let mut queue = Backlog::default();
        assert!(queue.admit(&commands, "owner".into(), event(1)));
        queue.closed = true;
        assert!(!queue.admit(&commands, "owner".into(), event(2)));
        assert_eq!(queue.relay.len(), 1);
    }
}
