use super::Notification;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::broadcast::{
    Receiver,
    error::{RecvError, TryRecvError},
};

pub(crate) enum Reception {
    Event(Notification),
    PreviewDropped,
}

pub(super) struct ExternalSubscriptionGuard(Arc<AtomicUsize>);
impl ExternalSubscriptionGuard {
    pub(super) fn acquire(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count.clone())
    }
}
impl Drop for ExternalSubscriptionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// The two broadcast lanes share the Hub's publication sequence. Keep at most
/// one lookahead per lane so a surviving preview cannot overtake a reliable event.
pub struct SubscriptionReceiver {
    reliable: Lane,
    preview: Lane,
    _external_guard: Option<ExternalSubscriptionGuard>,
}

struct Lane {
    receiver: Receiver<Notification>,
    head: Option<Notification>,
    closed: bool,
}

impl Lane {
    fn new(receiver: Receiver<Notification>) -> Self {
        Self {
            receiver,
            head: None,
            closed: false,
        }
    }

    fn peek(&mut self) -> Result<Option<u64>, u64> {
        if self.head.is_none() && !self.closed {
            match self.receiver.try_recv() {
                Ok(event) => self.head = Some(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Closed) => self.closed = true,
                Err(TryRecvError::Lagged(count)) => return Err(count),
            }
        }
        Ok(self.head.as_ref().map(|event| event.sequence))
    }

    async fn wait(&mut self) -> Result<(), RecvError> {
        match self.receiver.recv().await {
            Ok(event) => self.head = Some(event),
            Err(RecvError::Closed) => self.closed = true,
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

impl SubscriptionReceiver {
    pub(super) fn new(
        reliable: Receiver<Notification>,
        preview: Receiver<Notification>,
        external_guard: Option<ExternalSubscriptionGuard>,
    ) -> Self {
        Self {
            reliable: Lane::new(reliable),
            preview: Lane::new(preview),
            _external_guard: external_guard,
        }
    }

    fn try_receive(&mut self) -> Result<Reception, TryRecvError> {
        let mut reliable = self.reliable.peek().map_err(TryRecvError::Lagged)?;
        let Ok(preview) = self.preview.peek() else {
            return Ok(Reception::PreviewDropped);
        };
        if reliable.is_none() && preview.is_some() {
            // A publisher may have sent a reliable event between the first
            // peek and this preview. With the preview ordinal in hand, recheck.
            reliable = self.reliable.peek().map_err(TryRecvError::Lagged)?;
        }
        let next = match (reliable, preview) {
            (None, None) if self.reliable.closed && self.preview.closed => {
                return Err(TryRecvError::Closed);
            }
            (None, None) => return Err(TryRecvError::Empty),
            (Some(reliable), Some(preview)) if reliable < preview => &mut self.reliable,
            (_, Some(_)) => &mut self.preview,
            (Some(_), None) => &mut self.reliable,
        };
        Ok(Reception::Event(next.head.take().expect("peeked event")))
    }

    pub(crate) async fn receive(&mut self) -> Result<Reception, RecvError> {
        loop {
            match self.try_receive() {
                Ok(result) => return Ok(result),
                Err(TryRecvError::Closed) => return Err(RecvError::Closed),
                Err(TryRecvError::Lagged(count)) => return Err(RecvError::Lagged(count)),
                Err(TryRecvError::Empty) => {}
            }
            tokio::select! {
                result = self.reliable.wait(), if !self.reliable.closed => result?,
                result = self.preview.wait(), if !self.preview.closed => {
                    if let Err(RecvError::Lagged(_)) = result {
                        return Ok(Reception::PreviewDropped);
                    }
                }
            }
        }
    }

    pub async fn recv(&mut self) -> Result<Notification, RecvError> {
        loop {
            if let Reception::Event(event) = self.receive().await? {
                return Ok(event);
            }
        }
    }

    pub fn try_recv(&mut self) -> Result<Notification, TryRecvError> {
        loop {
            if let Reception::Event(event) = self.try_receive()? {
                return Ok(event);
            }
        }
    }
}
