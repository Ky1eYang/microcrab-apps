//! Feature-gated in-process carrier adapter for cross-crate recovery acceptance tests.
//!
//! Pairing, Live dispatch, NativeHost effects, and the durable receipt store are real.
//! The frame transport is an in-process channel so tests can deliberately drop one ACK.

use crate::{
    Bridge,
    session::{ControlDecision, Live, negotiate_control},
};
use microcrab_host_protocol::{BindingScope, HostDescriptor, HostFrame, NativeControlFeatures};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
pub struct EffectCounter(Arc<AtomicUsize>);

impl EffectCounter {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// Drives the production Host `Live` control path while leaving frame delivery
/// under test control. It does not replace Bridge execution or receipt storage.
pub struct BridgeControl {
    bridge: Arc<Bridge>,
    live: Arc<Live>,
    replies: mpsc::Receiver<HostFrame>,
    _chunks: mpsc::Receiver<HostFrame>,
    _diagnostics: mpsc::Receiver<HostFrame>,
    descriptor: HostDescriptor,
    lease_generation: String,
}

impl BridgeControl {
    pub async fn open(
        root: &Path,
        scope: BindingScope,
        effects: EffectCounter,
    ) -> Result<Self, String> {
        let (bridge, token) = Bridge::open(root).map_err(|error| error.to_string())?;
        *bridge.test_effect_counter.lock().await = Some(Arc::clone(&effects.0));
        let hello = bridge
            .authenticate(HostFrame::Pair {
                token,
                scope,
                directory: None,
                expected_host_id: None,
                expected_workspace_id: None,
                expected_descriptor_digest: None,
                expected_workspace_root: None,
            })
            .await
            .map_err(|error| error.to_string())?;
        let (descriptor, lease_generation) = match hello {
            HostFrame::Hello {
                descriptor,
                lease_generation,
                ..
            } => (descriptor, lease_generation),
            _ => return Err("Host pairing did not return Hello".into()),
        };
        let (_, features) =
            negotiate_control(&bridge, &lease_generation, NativeControlFeatures::default())
                .await
                .map_err(|error| error.to_string())?;
        let (control, replies) = mpsc::channel(32);
        let (chunks, chunk_receiver) = mpsc::channel(8);
        let (diagnostics, diagnostic_receiver) = mpsc::channel(8);
        let live = Live::new(
            Arc::clone(&bridge),
            lease_generation.clone(),
            control,
            chunks,
            diagnostics,
            true,
            (false, false, features),
        );
        Ok(Self {
            bridge,
            live,
            replies,
            _chunks: chunk_receiver,
            _diagnostics: diagnostic_receiver,
            descriptor,
            lease_generation,
        })
    }

    pub fn descriptor(&self) -> &HostDescriptor {
        &self.descriptor
    }

    pub fn lease_generation(&self) -> &str {
        &self.lease_generation
    }

    pub async fn dispatch(&self, frame: HostFrame) -> Result<(), String> {
        match self.live.on_control(frame).await {
            ControlDecision::Continue => Ok(()),
            ControlDecision::Stop(reason) => Err(format!("Host control stopped: {reason}")),
        }
    }

    pub async fn next_frame(&mut self) -> Option<HostFrame> {
        self.replies.recv().await
    }

    pub async fn shutdown(self) {
        self.live.shutdown("test_carrier_closed").await;
        drop(self.live);
        drop(self.bridge);
    }
}
