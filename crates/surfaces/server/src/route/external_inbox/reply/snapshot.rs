//! Ordinary reply JSON projected from a single authenticated snapshot.
use super::{ReplySnapshot, status_reason};
use microcrab_session::state::communication::reply::DialogueReplyChunk;
use serde::{Serialize, Serializer, ser::SerializeSeq};
use std::fmt;

pub(super) struct JsonReply {
    pub(super) alias: String,
    pub(super) snapshot: ReplySnapshot,
}

impl Serialize for JsonReply {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Fields<'a> {
            dialogue_id: &'a str,
            speaker_identity: &'a str,
            status: &'static str,
            settled_turn: Option<u64>,
            chunks: Chunks<'a>,
            aggregated_reply: Option<Aggregated<'a>>,
            reason: Option<&'static str>,
        }
        let (status, reason) = status_reason(&self.snapshot);
        let reply = self.snapshot.reply.as_ref();
        let chunks = reply.map_or(&[][..], |reply| reply.chunks());
        Fields {
            dialogue_id: &self.alias,
            speaker_identity: &self.snapshot.speaker_identity,
            status,
            settled_turn: reply
                .filter(|reply| reply.terminal().is_some())
                .map(|reply| reply.binding().turn().number()),
            chunks: Chunks(chunks),
            aggregated_reply: (!chunks.is_empty()).then_some(Aggregated(chunks)),
            reason,
        }
        .serialize(serializer)
    }
}

struct Chunks<'a>(&'a [DialogueReplyChunk]);

impl Serialize for Chunks<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Chunk<'a> {
            index: u64,
            message: &'a str,
            is_final: bool,
            at_ms: u64,
        }
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for chunk in self.0 {
            sequence.serialize_element(&Chunk {
                index: chunk.index(),
                message: chunk.message(),
                is_final: chunk.is_final(),
                at_ms: chunk.at_ms(),
            })?;
        }
        sequence.end()
    }
}

struct Aggregated<'a>(&'a [DialogueReplyChunk]);

impl Serialize for Aggregated<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl fmt::Display for Aggregated<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, chunk) in self.0.iter().enumerate() {
            if index != 0 {
                formatter.write_str("\n\n")?;
            }
            formatter.write_str(chunk.message())?;
        }
        Ok(())
    }
}
