//! Bounded content framing, compression, chunking, digest verification and manifest assembly
//! shared by the SQLite and PostgreSQL 30-table adapters (Storage v3).
//!
//! Frame format (every stored `contents.inline_bytes` and `content_chunks.chunk` blob):
//! - `0x00` + `raw_bytes`: uncompressed frame (exact length `1 + raw_len`).
//! - `0x01` + `raw_len_u32_le` + `raw_deflate`: raw-deflate compressed frame (level 3),
//!   selected only when `raw_len >= 64` and `5 + compressed_len < 1 + raw_len`.
//!
//! Invariant: every canonical encoded frame has length `1 <= encoded.len() <= raw_len + 1`.
//! `ContentRef.digest` and `contents.length` always describe the canonical uncompressed bytes.

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use microcrab_storage::ir::{StoreError, StoreResult};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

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

/// Default logical chunk size `F` reused from Core's `SQLITE_FRAME_BYTES` (1 MiB).
pub const DEFAULT_CHUNK_BYTES: usize = 1024 * 1024;

/// Maximum framing overhead above a logical frame size (`0x00` raw tag byte).
pub const MAX_ENCODED_FRAME_OVERHEAD: usize = 1;

const FRAME_TAG_RAW: u8 = 0x00;
const FRAME_TAG_DEFLATE: u8 = 0x01;
const MIN_COMPRESS_BYTES: usize = 64;
const DEFLATE_LEVEL: u32 = 3;
const DEFLATE_HEADER_BYTES: usize = 5;

/// Encode one logical frame using raw-deflate only when it strictly shrinks the frame.
pub(crate) fn encode_frame(raw: &[u8]) -> Result<Vec<u8>, String> {
    let raw_tag_len = raw
        .len()
        .checked_add(MAX_ENCODED_FRAME_OVERHEAD)
        .ok_or_else(|| "content frame length overflow".to_string())?;
    if raw.len() >= MIN_COMPRESS_BYTES
        && let Ok(declared_len) = u32::try_from(raw.len())
    {
        let mut encoded = Vec::new();
        if encoded.try_reserve(raw.len()).is_ok() {
            encoded.push(FRAME_TAG_DEFLATE);
            encoded.extend_from_slice(&declared_len.to_le_bytes());
            let mut encoder = DeflateEncoder::new(encoded, Compression::new(DEFLATE_LEVEL));
            if encoder.write_all(raw).is_ok()
                && let Ok(encoded) = encoder.finish()
                && encoded.len() < raw_tag_len
            {
                return Ok(encoded);
            }
        }
    }
    let mut out = Vec::new();
    out.try_reserve_exact(raw_tag_len)
        .map_err(|e| format!("content frame allocation failed: {e}"))?;
    out.push(FRAME_TAG_RAW);
    out.extend_from_slice(raw);
    Ok(out)
}

/// Decode one encoded v3 frame directly into `out`, strictly capped at `expected_raw_len`.
pub(crate) fn decode_frame_into(
    encoded: &[u8],
    expected_raw_len: usize,
    out: &mut Vec<u8>,
) -> StoreResult<()> {
    let Some((&tag, payload)) = encoded.split_first() else {
        return Err(StoreError::Corrupt("empty content frame".into()));
    };
    match tag {
        FRAME_TAG_RAW => {
            if payload.len() != expected_raw_len {
                return Err(StoreError::Corrupt(format!(
                    "raw content frame length mismatch: expected {expected_raw_len}, got {}",
                    payload.len()
                )));
            }
            out.try_reserve(expected_raw_len).map_err(|e| {
                StoreError::ExhaustedBudget(format!(
                    "content reconstruction allocation failed: {e}"
                ))
            })?;
            out.extend_from_slice(payload);
            Ok(())
        }
        FRAME_TAG_DEFLATE => {
            if expected_raw_len == 0 || encoded.len() < DEFLATE_HEADER_BYTES {
                return Err(StoreError::Corrupt(
                    "invalid compressed content frame header".into(),
                ));
            }
            // Canonical deflate frames satisfy 5 + compressed < 1 + raw, so encoded.len() <= raw.
            if encoded.len() > expected_raw_len {
                return Err(StoreError::Corrupt(format!(
                    "compressed content frame exceeds logical length: {} > {expected_raw_len}",
                    encoded.len()
                )));
            }
            let declared_len =
                u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
            if declared_len != expected_raw_len {
                return Err(StoreError::Corrupt(format!(
                    "compressed content frame declared length mismatch: expected {expected_raw_len}, got {declared_len}"
                )));
            }
            let compressed = &payload[4..];
            let start = out.len();
            let mut decoder = DeflateDecoder::new(compressed);
            let limit = (expected_raw_len as u64).saturating_add(1);
            let mut written = 0usize;
            let mut buf = [0u8; 8192];
            loop {
                let remaining_cap = limit.saturating_sub(written as u64);
                let mut reader = (&mut decoder).take(remaining_cap);
                let n = match reader.read(&mut buf) {
                    Ok(n) => n,
                    Err(e) => {
                        out.truncate(start);
                        return Err(StoreError::Corrupt(format!(
                            "compressed content frame decode failed: {e}"
                        )));
                    }
                };
                if n == 0 {
                    break;
                }
                let Some(next_written) = written.checked_add(n) else {
                    out.truncate(start);
                    return Err(StoreError::Corrupt(
                        "compressed content frame length overflow".into(),
                    ));
                };
                if next_written > expected_raw_len {
                    out.truncate(start);
                    return Err(StoreError::Corrupt(
                        "compressed content frame exceeded declared length".into(),
                    ));
                }
                if let Err(e) = out.try_reserve(n) {
                    out.truncate(start);
                    return Err(StoreError::ExhaustedBudget(format!(
                        "content reconstruction allocation failed: {e}"
                    )));
                }
                out.extend_from_slice(&buf[..n]);
                written = next_written;
            }
            if written != expected_raw_len {
                out.truncate(start);
                return Err(StoreError::Corrupt(format!(
                    "compressed content frame truncated: expected {expected_raw_len}, got {written}"
                )));
            }
            if decoder.total_in() != compressed.len() as u64 {
                out.truncate(start);
                return Err(StoreError::Corrupt(
                    "compressed content frame contains trailing bytes".into(),
                ));
            }
            Ok(())
        }
        other => Err(StoreError::Corrupt(format!(
            "unknown content frame codec tag 0x{other:02x}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedContent {
    pub digest: [u8; 32],
    pub length: i64,
    pub inline_bytes: Option<Vec<u8>>,
    pub chunks: Vec<Vec<u8>>,
}

/// Split `bytes` by logical `frame_cap` into an encoded inline frame or encoded chunks.
/// `digest` and `length` always describe the canonical uncompressed bytes.
pub fn prepare_content(bytes: &[u8], frame_cap: usize) -> Result<PreparedContent, String> {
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
            inline_bytes: Some(encode_frame(bytes)?),
            chunks: Vec::new(),
        });
    }
    let mut chunks = Vec::with_capacity(bytes.len().div_ceil(frame_cap));
    for slice in bytes.chunks(frame_cap) {
        chunks.push(encode_frame(slice)?);
    }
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

/// Accumulate only validated frames using bounded streaming decompression.
/// The manifest cannot force an unbounded reservation, and just one driver row stays in flight.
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
            (0, Some(encoded)) => decode_frame_into(encoded, this.length, &mut this.bytes)?,
            (0, None) => {
                return Err(StoreError::Corrupt(
                    "missing or invalid inline bytes".into(),
                ));
            }
            (_, Some(_)) => return Err(StoreError::Corrupt("mixed content representation".into())),
            (_, None) => {}
        }
        Ok(this)
    }

    pub(crate) fn push(&mut self, ordinal: i64, part: Option<&[u8]>) -> StoreResult<()> {
        if ordinal != self.next || self.next >= self.count {
            return Err(StoreError::Corrupt(format!(
                "unexpected content chunk ordinal {ordinal}"
            )));
        }
        let encoded =
            part.ok_or_else(|| StoreError::Corrupt("missing or oversized chunk".into()))?;
        let required = self.frame_cap.min(self.length - self.bytes.len());
        decode_frame_into(encoded, required, &mut self.bytes)?;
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

/// Reassemble already materialized encoded frames with an explicit logical `frame_cap`.
pub fn verify_and_reassemble(
    expected_digest: &[u8; 32],
    expected_length: i64,
    inline_bytes: Option<&[u8]>,
    chunks: &[(i64, Vec<u8>)],
    expected_chunk_count: i64,
    frame_cap: usize,
) -> Result<Vec<u8>, String> {
    let mut assembly = ContentAssembly::new(
        expected_length,
        expected_chunk_count,
        inline_bytes,
        frame_cap,
    )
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

    fn pseudo_random(len: usize) -> Vec<u8> {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            out.push((x >> 24) as u8);
        }
        out
    }

    fn deflate_raw(input: &[u8]) -> Vec<u8> {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
        enc.write_all(input).unwrap();
        enc.finish().unwrap()
    }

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
                .map(|(i, c)| (i as i64, c.clone()))
                .collect();
            let got = verify_and_reassemble(
                &p.digest,
                p.length,
                p.inline_bytes.as_deref(),
                &indexed,
                expected_chunks as i64,
                f,
            )
            .expect("reassemble");
            assert_eq!(got, input);
        }
    }

    #[test]
    fn framing_compresses_text_and_keeps_incompressible_1mib_raw() {
        let text = "microcrab storage v3 compressible payload\n".repeat(400);
        let p = prepare_content(text.as_bytes(), DEFAULT_CHUNK_BYTES).unwrap();
        let inline = p.inline_bytes.as_deref().unwrap();
        assert_eq!(inline[0], FRAME_TAG_DEFLATE);
        assert!(inline.len() < text.len() / 10);
        assert_eq!(
            verify_and_reassemble(
                &p.digest,
                p.length,
                Some(inline),
                &[],
                0,
                DEFAULT_CHUNK_BYTES
            )
            .unwrap(),
            text.as_bytes()
        );

        let random = pseudo_random(DEFAULT_CHUNK_BYTES);
        let pr = prepare_content(&random, DEFAULT_CHUNK_BYTES).unwrap();
        let raw_inline = pr.inline_bytes.as_deref().unwrap();
        assert_eq!(raw_inline[0], FRAME_TAG_RAW);
        assert_eq!(
            raw_inline.len(),
            DEFAULT_CHUNK_BYTES + MAX_ENCODED_FRAME_OVERHEAD
        );
        assert_eq!(
            verify_and_reassemble(
                &pr.digest,
                pr.length,
                Some(raw_inline),
                &[],
                0,
                DEFAULT_CHUNK_BYTES
            )
            .unwrap(),
            random
        );
    }

    #[test]
    fn decode_rejects_zip_bomb_bad_tags_declared_mismatch_truncated_and_trailing() {
        // Zip-bomb: 1 MiB of zeros compresses to ~1 KiB, claim expected_raw_len = 128.
        let bomb_payload = deflate_raw(&vec![0u8; 1024 * 1024]);
        let mut bomb = Vec::with_capacity(5 + bomb_payload.len());
        bomb.push(FRAME_TAG_DEFLATE);
        bomb.extend_from_slice(&128u32.to_le_bytes());
        bomb.extend_from_slice(&bomb_payload);
        // Oversized check catches len > 128 first, so craft a 2 MiB bomb whose stream is tiny
        // while expected_raw_len is larger than encoded.len() (2048 < 1 MiB).
        let small_bomb_payload = deflate_raw(&vec![0u8; 64 * 1024]);
        assert!(small_bomb_payload.len() + 5 < 2048);
        let mut small_bomb = Vec::new();
        small_bomb.push(FRAME_TAG_DEFLATE);
        small_bomb.extend_from_slice(&2048u32.to_le_bytes());
        small_bomb.extend_from_slice(&small_bomb_payload);
        let mut out = Vec::new();
        assert!(matches!(
            decode_frame_into(&bomb, 128, &mut out),
            Err(StoreError::Corrupt(_))
        ));
        assert!(matches!(
            decode_frame_into(&small_bomb, 2048, &mut out),
            Err(StoreError::Corrupt(_))
        ));
        assert!(
            out.len() <= 2048,
            "decoder must never buffer beyond expected length"
        );

        // Unknown codec tag.
        assert!(matches!(
            decode_frame_into(&[0x7f, 1, 2, 3], 3, &mut out),
            Err(StoreError::Corrupt(_))
        ));

        // Declared length mismatch.
        let valid_raw = vec![b'a'; 1024];
        let valid_enc = encode_frame(&valid_raw).unwrap();
        assert_eq!(valid_enc[0], FRAME_TAG_DEFLATE);
        let mut bad_declared = valid_enc.clone();
        bad_declared[1..5].copy_from_slice(&1023u32.to_le_bytes());
        assert!(matches!(
            decode_frame_into(&bad_declared, 1024, &mut out),
            Err(StoreError::Corrupt(_))
        ));

        // Truncated deflate stream.
        let truncated = &valid_enc[..valid_enc.len() - 1];
        assert!(matches!(
            decode_frame_into(truncated, 1024, &mut out),
            Err(StoreError::Corrupt(_))
        ));

        // Trailing garbage byte after deflate stream.
        let mut trailing = valid_enc.clone();
        trailing.push(0x42);
        assert!(matches!(
            decode_frame_into(&trailing, 1024, &mut out),
            Err(StoreError::Corrupt(_))
        ));
    }

    #[test]
    fn reassembly_rejects_missing_reordered_and_corrupt_chunks() {
        let input = pseudo_random(150);
        let p = prepare_content(&input, 64).expect("prepare");
        assert_eq!(p.chunks.len(), 3);
        let reordered = vec![
            (1, p.chunks[1].clone()),
            (0, p.chunks[0].clone()),
            (2, p.chunks[2].clone()),
        ];
        assert!(verify_and_reassemble(&p.digest, p.length, None, &reordered, 3, 64).is_err());

        let mut corrupt = vec![
            (0, p.chunks[0].clone()),
            (1, p.chunks[1].clone()),
            (2, p.chunks[2].clone()),
        ];
        corrupt[1].1[1] ^= 0xff;
        assert!(verify_and_reassemble(&p.digest, p.length, None, &corrupt, 3, 64).is_err());
    }
}
