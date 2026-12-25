//! Bounded content framing, chunking, digest verification and manifest assembly
//! shared by the SQLite and PostgreSQL 30-table adapters.

use microcrab_storage::ir::{StoreError, StoreResult};
use sha2::{Digest, Sha256};

/// A committed object with a digest must resolve, even for an empty file.
/// Missing objects and shortcuts are handled before calling this helper.
pub(super) fn library_payload(data: Option<Vec<u8>>, length: u64) -> StoreResult<Vec<u8>> {
    let data = data.ok_or_else(|| StoreError::Corrupt("library content missing".into()))?;
    if data.len() as u64 != length {
        return Err(StoreError::Corrupt(
            "library content length mismatch".into(),
        ));
    }
    Ok(data)
}

/// Default chunk size `F` reused from Core's `SQLITE_FRAME_BYTES` (1 MiB).
pub const DEFAULT_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedContent<'a> {
    pub digest: [u8; 32],
    pub length: i64,
    pub inline_bytes: Option<&'a [u8]>,
    pub chunks: Vec<&'a [u8]>,
}

/// Split `bytes` into an inline manifest (`len <= frame_cap`) or contiguous chunks.
pub fn prepare_content<'a>(
    bytes: &'a [u8],
    frame_cap: usize,
) -> Result<PreparedContent<'a>, String> {
    if frame_cap == 0 {
        return Err("content frame_cap must be positive".into());
    }
    let length = i64::try_from(bytes.len()).map_err(|_| "content length overflow".to_string())?;
    let hash = Sha256::digest(bytes);
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hash);
    if bytes.len() <= frame_cap {
        return Ok(PreparedContent {
            digest,
            length,
            inline_bytes: Some(bytes),
            chunks: Vec::new(),
        });
    }
    let chunks: Vec<&'a [u8]> = bytes.chunks(frame_cap).collect();
    Ok(PreparedContent {
        digest,
        length,
        inline_bytes: None,
        chunks,
    })
}

/// Validate the layout before using any untrusted manifest value as a size.
pub(crate) fn checked_chunk_count(length: i64, count: i64, frame_cap: usize) -> StoreResult<u64> {
    if frame_cap == 0 {
        return Err(StoreError::InvalidInput(
            "frame_cap must be positive".into(),
        ));
    }
    let length = usize::try_from(length)
        .ok()
        .filter(|&len| len <= isize::MAX as usize)
        .ok_or_else(|| StoreError::Corrupt("unrepresentable content length".into()))?;
    let expected = if length <= frame_cap {
        0
    } else {
        length.div_ceil(frame_cap)
    };
    if usize::try_from(count).ok() != Some(expected) {
        return Err(StoreError::Corrupt(format!(
            "noncanonical chunk count: expected {expected}, got {count}"
        )));
    }
    Ok(expected as u64)
}

/// Accumulate only validated frames. The manifest cannot force a reservation.
/// The output Vec belongs to ContentPort, with just one driver row in flight.
pub(crate) struct ContentAssembly {
    length: usize,
    frame_cap: usize,
    next: i64,
    count: i64,
    bytes: Vec<u8>,
}

impl ContentAssembly {
    pub(crate) fn new(
        length: i64,
        count: i64,
        inline: Option<&[u8]>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        checked_chunk_count(length, count, frame_cap)?;
        let mut this = Self {
            length: length as usize,
            frame_cap,
            next: 0,
            count,
            bytes: Vec::new(),
        };
        match (count, inline) {
            (0, Some(bytes)) if bytes.len() == this.length => this.extend(bytes)?,
            (0, _) => {
                return Err(StoreError::Corrupt(
                    "missing or invalid inline bytes".into(),
                ));
            }
            (_, Some(_)) => return Err(StoreError::Corrupt("mixed content representation".into())),
            (_, None) => {}
        }
        Ok(this)
    }

    fn extend(&mut self, part: &[u8]) -> StoreResult<()> {
        self.bytes.try_reserve(part.len()).map_err(|e| {
            StoreError::ExhaustedBudget(format!("content reconstruction allocation failed: {e}"))
        })?;
        self.bytes.extend_from_slice(part);
        Ok(())
    }

    pub(crate) fn push(&mut self, ordinal: i64, part: Option<&[u8]>) -> StoreResult<()> {
        if ordinal != self.next || self.next >= self.count {
            return Err(StoreError::Corrupt(format!(
                "unexpected content chunk ordinal {ordinal}"
            )));
        }
        let part = part.ok_or_else(|| StoreError::Corrupt("missing or oversized chunk".into()))?;
        let required = self.frame_cap.min(self.length - self.bytes.len());
        if part.len() != required {
            return Err(StoreError::Corrupt(format!(
                "chunk {ordinal} length mismatch: expected {required}, got {}",
                part.len()
            )));
        }
        self.extend(part)?;
        self.next += 1;
        Ok(())
    }

    pub(crate) fn finish(self, expected_digest: &[u8; 32]) -> StoreResult<Vec<u8>> {
        if self.next != self.count || self.bytes.len() != self.length {
            return Err(StoreError::Corrupt("incomplete content frames".into()));
        }
        if Sha256::digest(&self.bytes).as_slice() != expected_digest {
            return Err(StoreError::Corrupt("content digest mismatch".into()));
        }
        Ok(self.bytes)
    }
}

/// For already materialized frames the first non-tail chunk defines the width.
/// Durable readers use ContentAssembly directly with their configured width.
pub fn verify_and_reassemble(
    expected_digest: &[u8; 32],
    expected_length: i64,
    inline_bytes: Option<&[u8]>,
    chunks: &[(i64, Vec<u8>)],
    expected_chunk_count: i64,
) -> Result<Vec<u8>, String> {
    let width = chunks.first().map_or(usize::MAX, |(_, part)| part.len());
    let mut assembly =
        ContentAssembly::new(expected_length, expected_chunk_count, inline_bytes, width)
            .map_err(|e| e.to_string())?;
    for (ordinal, part) in chunks {
        assembly
            .push(*ordinal, Some(part))
            .map_err(|e| e.to_string())?;
    }
    assembly.finish(expected_digest).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_handles_empty_boundary_and_multiframe_values() {
        let f = 64usize;
        for (len, expected_chunks) in [(0, 0), (f - 1, 0), (f, 0), (f + 1, 2), (f * 3 + 5, 4)] {
            let input = vec![0x55u8; len];
            let p = prepare_content(&input, f).expect("prepare");
            assert_eq!(p.chunks.len(), expected_chunks);
            let indexed: Vec<(i64, Vec<u8>)> = p
                .chunks
                .iter()
                .enumerate()
                .map(|(i, c)| (i as i64, (*c).to_vec()))
                .collect();
            let got = verify_and_reassemble(
                &p.digest,
                p.length,
                p.inline_bytes,
                &indexed,
                expected_chunks as i64,
            )
            .expect("reassemble");
            assert_eq!(got, input);
        }
    }

    #[test]
    fn reassembly_rejects_missing_reordered_and_corrupt_chunks() {
        let input = vec![0x11u8; 150];
        let p = prepare_content(&input, 64).expect("prepare");
        assert_eq!(p.chunks.len(), 3);
        let reordered = vec![
            (1, p.chunks[1].to_vec()),
            (0, p.chunks[0].to_vec()),
            (2, p.chunks[2].to_vec()),
        ];
        assert!(verify_and_reassemble(&p.digest, p.length, None, &reordered, 3).is_err());

        let mut corrupt = vec![
            (0, p.chunks[0].to_vec()),
            (1, p.chunks[1].to_vec()),
            (2, p.chunks[2].to_vec()),
        ];
        corrupt[1].1[0] ^= 0xff;
        assert!(verify_and_reassemble(&p.digest, p.length, None, &corrupt, 3).is_err());
    }
}
