//! Capture history between real inbox admissions. Retain only small witnesses
//! across samples so the probe itself never pins a Session's shared queue.
use super::{
    AgentId, AppStorage, BODY, CAP, ContentDomain, Digest32, RuntimeJournalBackend,
    HistoryNodeEntry, HistoryNodeKind, Instant, JournalPort, OwnerScope, QUEUE, Recover, Session,
    WriteProbe, json, signature,
};
use microcrab_session::state::communication::inbox::extend_admission_digest;
use microcrab_storage::history::RestoreTarget;
use std::collections::BTreeMap;

pub(super) struct Checkpoints {
    tip: HistoryNodeEntry,
    samples: Vec<(usize, Digest32, Digest32)>,
    first_bytes: Option<usize>,
}

async fn selected(s: &AppStorage) -> HistoryNodeEntry {
    let scope = OwnerScope::new("owner").unwrap();
    let head = JournalPort::get_head(&**s.backend(), &scope, QUEUE)
        .await
        .unwrap()
        .unwrap();
    s.backend()
        .get_node(&scope, QUEUE, head.selected.unwrap())
        .await
        .unwrap()
        .unwrap()
}

impl Checkpoints {
    pub(super) async fn begin(s: &AppStorage, session: &Session) -> Self {
        let baseline = session.checkpoint().await.unwrap();
        assert!(
            baseline
                .state
                .communication
                .unwrap()
                .inbox
                .pending
                .is_empty()
        );
        Self {
            tip: selected(s).await,
            samples: Vec::new(),
            first_bytes: None,
        }
    }

    pub(super) async fn publish(
        &mut self,
        s: &AppStorage,
        label: &str,
        probe: &WriteProbe,
        session: &Session,
        q: usize,
        close: bool,
    ) {
        assert!(session.inbox_snapshot().paused);
        let comm = session.state().communication.unwrap();
        let inbox = &comm.inbox;
        assert_eq!(inbox.pending.len(), q, "{label} Q={q}");
        assert_eq!(inbox.receipts.len(), q, "{label} Q={q}");
        let expected = signature(inbox);
        let digest = inbox
            .receipts
            .iter()
            .try_fold([0; 32], extend_admission_digest)
            .unwrap();

        let started = Instant::now();
        if close {
            session.close().await.unwrap();
        } else {
            session.checkpoint().await.unwrap();
        }
        let elapsed = started.elapsed().as_micros();

        let op = if label == "file" { "UPSERT" } else { "INSERT" };
        let head_op = if label == "file" { "UPSERT" } else { "UPDATE" };
        let mut writes = BTreeMap::from([
            (("history_nodes".into(), op.into()), 1),
            (("journal_commits".into(), op.into()), 1),
            (("journal_heads".into(), head_op.into()), 1),
        ]);
        if label != "file" {
            writes.insert(("contents".into(), "INSERT".into()), 1);
        }
        assert_eq!(
            probe.take_counts().await,
            writes,
            "{label} Q={q} close={close}"
        );
        let node = selected(s).await;
        assert_eq!(node.kind, HistoryNodeKind::SessionPatch, "{label} Q={q}");
        assert_ne!(node.node, self.tip.node, "{label} Q={q}");
        assert_eq!(node.parent_node, Some(self.tip.node), "{label} Q={q}");
        assert_eq!(node.replay_nodes, self.tip.replay_nodes + 1);
        let domain = ContentDomain::Session {
            owner: "owner".into(),
            session_id: QUEUE.into(),
        };
        let raw = s
            .backend()
            .get_bytes(&domain, node.payload)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Digest32::of_bytes(&raw), node.payload);
        // Only a new frame. Even re-submitting an existing carrier as a
        // deduplicated segment would increase replay_bytes beyond this bound.
        assert_eq!(node.replay_bytes - self.tip.replay_bytes, raw.len() as u64);
        assert!(raw.len() <= CAP, "{label} Q={q} bytes={}", raw.len());
        let initial = *self.first_bytes.get_or_insert(raw.len());
        // Allow decimal widths of the counters and the fixed-size digest.
        assert!(
            raw.len().abs_diff(initial) <= 512,
            "{label} Q={q} bytes={}",
            raw.len()
        );
        let text = std::str::from_utf8(&raw).unwrap();
        assert!(!text.contains(BODY) && !text.contains("queued-"));
        let frame: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(frame["reset"], false);
        assert_eq!(
            frame["frozen_inbox"],
            json!({
                "agent": comm.identity.agent_id.as_str(),
                "admissions": q,
                "consumed": 0,
                "digest": Digest32::from_bytes(digest),
            }),
            "{label} Q={q}"
        );
        for key in ["receipts", "pending_upserts", "pending_removed"] {
            assert_eq!(frame[key], json!([]), "{label} Q={q} {key}");
        }
        assert_eq!(frame["receipt_len"], 0);
        assert!(frame.get("pending_order").is_none());
        let shell: serde_json::Value =
            serde_json::from_str(frame["metadata"]["shell"].as_str().unwrap()).unwrap();
        assert_eq!(
            shell["recover"]["state"]["communication"]["inbox"],
            json!({"revision": q, "next_ordinal": q, "pending": [], "receipts": []}),
            "{label} Q={q}"
        );
        eprintln!(
            "runtime-scale {label} Q={q} close={close} checkpoint_us={elapsed} frame_bytes={} writes={writes:?}",
            raw.len()
        );
        self.samples.push((q, node.node, expected));
        self.tip = node;
    }

    pub(super) async fn verify(
        mut self,
        s: &AppStorage,
        label: &str,
        agent: &AgentId,
        recovered: &Recover,
    ) -> Digest32 {
        let (q, node, expected) = self.samples.pop().unwrap();
        let comm = recovered.state.communication.as_ref().unwrap();
        assert_eq!(&comm.identity.agent_id, agent);
        assert_eq!(signature(&comm.inbox), expected, "{label} selected Q={q}");
        // Each earlier checkpoint has later sidecar admissions on disk.
        // A restore that just loads the live queue must fail this comparison.
        for (q, id, previous) in self.samples {
            let point = RuntimeJournalBackend::new(s.runtime_port(), "owner", QUEUE)
                .restore(RestoreTarget::Checkpoint {
                    checkpoint_id: id.to_hex(),
                })
                .await
                .unwrap();
            let comm = point.checkpoint.recover.state.communication.unwrap();
            assert_eq!(&comm.identity.agent_id, agent);
            assert_eq!(signature(&comm.inbox), previous, "{label} frozen Q={q}");
        }
        assert_eq!(selected(s).await.node, node, "{label} restore moved head");
        expected
    }
}
