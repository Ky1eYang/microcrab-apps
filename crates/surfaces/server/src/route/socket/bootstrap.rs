//! Selected-Session bootstrap transfer from one published Hub barrier.
use super::{
    ServerFrame, SessionQuery, SubscriptionResume,
    writer::{self, Delivery},
};
use crate::{
    auth::Principal,
    manager::{
        Subscription,
        publication::{self, BootstrapPiece, BootstrapSection},
    },
};
use microcrab_protocol::application::VERSION;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SocketBoundary {
    v: u16,
    subscription_id: String,
    generation: String,
    session_id: String,
    pub(super) sequence: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub(crate) enum Stage {
    Start {
        barrier: String,
        lineage: Option<String>,
        start_cursor: Option<u64>,
        end_cursor: Option<u64>,
        previous: Option<u64>,
        next_batch: usize,
        resume: SubscriptionResume,
    },
    Batch {
        barrier: String,
        index: usize,
        cursor: String,
        piece: Value,
    },
    Ready {
        barrier: String,
        next_batch: usize,
        permission_server_now_ms: Option<u64>,
    },
}

pub(super) async fn deliver(
    sender: &mpsc::Sender<Delivery>,
    cancellation: &CancellationToken,
    principal: &Principal,
    session_id: &str,
    subscription: &Subscription,
    mut pending: Value,
    query: &SessionQuery,
) -> Result<(), &'static str> {
    let view = &subscription.snapshot;
    // The sample is sent on the final frame from this authorized attempt.
    let permission_server_now_ms = pending["permissions"]
        .as_object_mut()
        .and_then(|permissions| permissions.remove("server_now_ms"))
        .and_then(|sample| sample.as_u64());
    let barrier = digest(&(
        "session-bootstrap-v1",
        &principal.owner,
        &principal.jti,
        session_id,
        &subscription.generation,
        subscription.sequence,
        view,
        &pending,
    ))?;
    let pieces = publication::bootstrap_pieces(&BootstrapSection::Snapshot, view)
        .into_iter()
        .chain(publication::bootstrap_pieces(
            &BootstrapSection::Pending,
            &pending,
        ))
        .collect::<Vec<_>>();
    let next_batch = resume_index(query.bootstrap_cursor.as_deref(), &barrier, &pieces)?;
    let lineage = publication::lineage(view);
    let boundary = SocketBoundary {
        v: VERSION,
        subscription_id: subscription.id.clone(),
        generation: subscription.generation.clone(),
        session_id: session_id.to_owned(),
        sequence: 0,
    };
    confirmed(
        sender,
        cancellation,
        &boundary,
        Stage::Start {
            barrier: barrier.clone(),
            lineage: lineage.map(str::to_owned),
            start_cursor: view["history_view"]["start_cursor"].as_u64(),
            end_cursor: view["history_view"]["end_cursor"].as_u64(),
            previous: view["next_cursor"].as_u64(),
            next_batch,
            resume: SubscriptionResume {
                mode: if query
                    .history_lineage
                    .as_deref()
                    .zip(lineage)
                    .is_some_and(|(old, current)| old != current)
                {
                    "reset"
                } else {
                    "fresh"
                },
            },
        },
    )
    .await?;
    for (index, piece) in pieces.iter().enumerate().skip(next_batch) {
        let cursor = batch_cursor(&barrier, index, piece)?;
        let piece = serde_json::to_value(piece).map_err(|_| "bootstrap_encode_failed")?;
        confirmed(
            sender,
            cancellation,
            &boundary,
            Stage::Batch {
                barrier: barrier.clone(),
                index,
                cursor,
                piece,
            },
        )
        .await?;
    }
    writer::send(
        sender,
        ServerFrame::SubscriptionBootstrap {
            boundary,
            stage: Stage::Ready {
                barrier,
                next_batch: pieces.len(),
                permission_server_now_ms,
            },
        },
        cancellation,
    )
    .await
}

fn resume_index(
    cursor: Option<&str>,
    barrier: &str,
    pieces: &[BootstrapPiece<'_>],
) -> Result<usize, &'static str> {
    let Some((claimed_barrier, rest)) = cursor
        .filter(|cursor| cursor.len() <= 160)
        .and_then(|cursor| cursor.split_once('.'))
    else {
        return Ok(0);
    };
    if claimed_barrier != barrier {
        return Ok(0);
    }
    let Some(next_batch) = rest
        .split_once('.')
        .and_then(|(next, _)| next.parse::<usize>().ok())
    else {
        return Ok(0);
    };
    let Some(index) = next_batch.checked_sub(1) else {
        return Ok(0);
    };
    match pieces.get(index) {
        Some(piece) if cursor == Some(batch_cursor(barrier, index, piece)?.as_str()) => {
            Ok(next_batch)
        }
        _ => Ok(0),
    }
}

fn batch_cursor(
    barrier: &str,
    index: usize,
    piece: &BootstrapPiece<'_>,
) -> Result<String, &'static str> {
    let proof = digest(&(barrier, index, piece))?;
    Ok(format!("{barrier}.{}.{proof}", index + 1))
}

async fn confirmed(
    sender: &mpsc::Sender<Delivery>,
    cancellation: &CancellationToken,
    boundary: &SocketBoundary,
    stage: Stage,
) -> Result<(), &'static str> {
    let (sent, delivered) = oneshot::channel();
    let frame = ServerFrame::SubscriptionBootstrap {
        boundary: boundary.clone(),
        stage,
    };
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err("delivery_cancelled"),
        result = async {
            sender.send(Delivery::Confirmed(frame, sent)).await.map_err(|_| "writer_closed")?;
            delivered.await.map_err(|_| "writer_closed")
        } => result,
    }
}

fn digest(value: &impl Serialize) -> Result<String, &'static str> {
    let mut hash = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut hash, value).map_err(|_| "bootstrap_encode_failed")?;
    Ok(format!("{:x}", hash.0.finalize()))
}

struct DigestWriter(Sha256);

impl std::io::Write for DigestWriter {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        self.0.update(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bootstrap_cursor_reopens_only_an_exact_piece_of_the_same_barrier() {
        let large = "🦀".repeat(32_768);
        let view = json!({
            "messages": [{"id":"first","text":large}, {"id":"second","text":"small"}],
            "state": {"client":{"value": true}},
        });
        let section = BootstrapSection::Snapshot;
        let pieces = publication::bootstrap_pieces(&section, &view);
        assert_eq!(pieces.len(), 3);
        let batch = |index: usize| serde_json::to_value(&pieces[index]).unwrap();
        assert_eq!(batch(0)["offset"], 0);
        assert_eq!(batch(0)["value"][0]["id"], "first");
        assert_eq!(batch(1)["offset"], 1);
        assert_eq!(batch(1)["value"][0]["id"], "second");
        assert_eq!(batch(2)["path"], json!(["state", "client"]));
        let barrier = digest(&("owner", "session", &view)).unwrap();
        let cursor = batch_cursor(&barrier, 0, &pieces[0]).unwrap();
        assert_eq!(resume_index(Some(&cursor), &barrier, &pieces).unwrap(), 1);
        let foreign = digest(&("foreign", "session", &view)).unwrap();
        assert_eq!(resume_index(Some(&cursor), &foreign, &pieces).unwrap(), 0);
        let stale = cursor.replacen(".1.", ".2.", 1);
        assert_eq!(resume_index(Some(&stale), &barrier, &pieces).unwrap(), 0);
    }
}
