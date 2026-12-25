//! Thread-scoped RAII bridge capturing structured Dashboard metrics before a
//! `UsageStreamHandle` write crosses the asynchronous Tokio worker boundary.

use super::app::AppStorage;
use microcrab_storage::usage::{UsageAppendHook, UsageMetadataCapture, UsageStreamHandle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};

/// Scoped to a synchronous `Auditor::publish` call. The ledger captures bytes on
/// that thread before enqueuing. Slow storage therefore cannot evict metadata,
/// and concurrent deliveries of the same origin cannot steal each other's data.
#[derive(Clone, Default)]
pub(crate) struct UsageMetricsBridge {
    inner: Arc<Mutex<HashMap<ThreadId, StagedMetrics>>>,
}

struct StagedMetrics {
    session: Option<String>,
    origin: String,
    encode: Option<Box<dyn FnOnce(&str) -> Option<Vec<u8>> + Send>>,
}

pub(crate) struct Publication {
    bridge: UsageMetricsBridge,
    previous: Option<StagedMetrics>,
}

impl Drop for Publication {
    fn drop(&mut self) {
        let mut staged = self.bridge.inner.lock().unwrap_or_else(|e| e.into_inner());
        let thread = thread::current().id();
        if let Some(previous) = self.previous.take() {
            staged.insert(thread, previous);
        } else {
            staged.remove(&thread);
        }
    }
}

impl UsageMetricsBridge {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn publish(&self, session: &str, origin: String, payload: Vec<u8>, forward: impl FnOnce()) {
        let _publication = self.stage(Some(session), origin, move |_| Some(payload));
        forward();
    }

    /// The bridge is private to one owner/root assembly. Shared functional
    /// clients learn the exact child from its own non-aggregate ledger at capture.
    #[must_use]
    pub(crate) fn stage(
        &self,
        session: Option<&str>,
        origin: String,
        encode: impl FnOnce(&str) -> Option<Vec<u8>> + Send + 'static,
    ) -> Publication {
        let metrics = StagedMetrics {
            session: session.map(str::to_owned),
            origin,
            encode: Some(Box::new(encode)),
        };
        let previous = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(thread::current().id(), metrics);
        Publication {
            bridge: self.clone(),
            previous,
        }
    }

    fn take(&self, session: &str, origin: &str) -> Option<Vec<u8>> {
        let mut staged = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let metrics = staged.get_mut(&thread::current().id())?;
        if metrics.session.as_deref().is_some_and(|id| id != session) || metrics.origin != origin {
            return None;
        }
        let encode = metrics.encode.take()?;
        drop(staged);
        encode(session)
    }

    pub(crate) fn capture_for(&self, session_id: String) -> UsageMetadataCapture {
        let bridge = self.clone();
        Arc::new(move |origin| bridge.take(&session_id, origin))
    }
}

pub(crate) fn usage_handle(
    storage: &AppStorage,
    owner: impl Into<String>,
    session_id: impl Into<String>,
    ledger: impl Into<String>,
) -> UsageStreamHandle {
    UsageStreamHandle::new(storage.runtime_port(), owner, session_id, ledger)
}

pub(crate) fn usage_handle_with_bridge(
    storage: &AppStorage,
    owner: impl Into<String>,
    session_id: impl Into<String>,
    ledger: impl Into<String>,
    bridge: &UsageMetricsBridge,
    on_append: UsageAppendHook,
) -> UsageStreamHandle {
    let sid = session_id.into();
    let capture = bridge.capture_for(sid.clone());
    UsageStreamHandle::new(storage.runtime_port(), owner, sid, ledger)
        .with_hooks(Some(capture), Some(on_append))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, Mutex as StdMutex};

    #[test]
    fn metrics_publication_is_nested_and_thread_scoped() {
        let bridge = UsageMetricsBridge::new();
        let mut outer = None;
        bridge.publish("s", "same".into(), vec![1], || {
            bridge.publish("s", "same".into(), vec![2], || {
                outer = bridge.take("s", "same");
            });
            assert_eq!(bridge.take("s", "same"), Some(vec![1]));
        });
        assert_eq!(outer, Some(vec![2]));
        assert_eq!(bridge.take("s", "same"), None);

        let barrier = Arc::new(Barrier::new(2));
        let observed = Arc::new(StdMutex::new(Vec::new()));
        let mut joins = Vec::new();
        for payload in [vec![3], vec![4]] {
            let bridge = bridge.clone();
            let barrier = barrier.clone();
            let observed = observed.clone();
            joins.push(thread::spawn(move || {
                bridge.publish("s", "same".into(), payload, || {
                    barrier.wait();
                    observed
                        .lock()
                        .unwrap()
                        .push(bridge.take("s", "same").unwrap());
                });
            }));
        }
        for join in joins {
            join.join().unwrap();
        }
        let mut observed = observed.lock().unwrap().clone();
        observed.sort();
        assert_eq!(observed, vec![vec![3], vec![4]]);
    }
}
