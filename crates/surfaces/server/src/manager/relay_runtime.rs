//! Stateless relay concurrency admission and shutdown coordination.
use crate::config::relay::RelayConfig;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub(crate) struct RelayRuntime {
    stop: CancellationToken,
    global: Arc<Semaphore>,
    accounts: Arc<Mutex<HashMap<String, usize>>>,
}

pub(crate) struct RelaySlot {
    owner: String,
    accounts: Arc<Mutex<HashMap<String, usize>>>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for RelaySlot {
    fn drop(&mut self) {
        let mut accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            accounts.entry(self.owner.clone())
        {
            if *entry.get() <= 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

impl RelayRuntime {
    pub(crate) fn new(config: &RelayConfig) -> Self {
        Self {
            stop: CancellationToken::new(),
            global: Arc::new(Semaphore::new(config.max_concurrent)),
            accounts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn stop(&self) {
        self.stop.cancel();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub(crate) fn stop_token(&self) -> &CancellationToken {
        &self.stop
    }

    pub(crate) fn try_admit(&self, owner: &str, max_per_owner: usize) -> Option<RelaySlot> {
        let permit = self.global.clone().try_acquire_owned().ok()?;
        let mut accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
        let active = accounts.entry(owner.to_owned()).or_default();
        if *active >= max_per_owner {
            return None;
        }
        *active += 1;
        Some(RelaySlot {
            owner: owner.to_owned(),
            accounts: self.accounts.clone(),
            _permit: permit,
        })
    }
}
