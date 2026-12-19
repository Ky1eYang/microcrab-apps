//! Deterministic pure-Rust SHA-1 (RFC 3174) and UUIDv5 (RFC 4122 / 9562)
//! idempotency key derivation with zero external crate dependencies.

/// Fixed MicroCrab A2A idempotency namespace UUID:
/// `9b2e8c40-6f1a-4d3b-8e5c-1a2b3c4d5e6f`
const MICROCRAB_A2A_NAMESPACE: [u8; 16] = [
    0x9b, 0x2e, 0x8c, 0x40, 0x6f, 0x1a, 0x4d, 0x3b, 0x8e, 0x5c, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f,
];

/// Compute RFC 3174 SHA-1 digest of `input`.
/// Used strictly for non-cryptographic RFC 4122 UUIDv5 collision-resistant idempotency keys.
pub(crate) fn sha1(input: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9 + 63) & !63);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Compute RFC 4122 / RFC 9562 UUIDv5 from a 16-byte namespace UUID and arbitrary name bytes.
pub(crate) fn uuid_v5(namespace: &[u8; 16], name: &[u8]) -> uuid::Uuid {
    let mut data = Vec::with_capacity(16 + name.len());
    data.extend_from_slice(namespace);
    data.extend_from_slice(name);
    let digest = sha1(&data);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50; // version 5
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 variant
    uuid::Uuid::from_bytes(bytes)
}

/// Deterministically derive a canonical lowercase hyphenated UUIDv5 operation_id
/// from the authenticated Session, exact credential incarnation witness, and A2A messageId.
pub(crate) fn derive_operation_id(
    session_id: &str,
    credential_witness: &[u8; 32],
    message_id: &str,
) -> String {
    let mut name = Vec::with_capacity(8 + session_id.len() + 32 + 8 + message_id.len());
    name.extend_from_slice(&(session_id.len() as u64).to_be_bytes());
    name.extend_from_slice(session_id.as_bytes());
    name.extend_from_slice(credential_witness);
    name.extend_from_slice(&(message_id.len() as u64).to_be_bytes());
    name.extend_from_slice(message_id.as_bytes());
    uuid_v5(&MICROCRAB_A2A_NAMESPACE, &name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_matches_rfc_3174_test_vectors() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn uuid_v5_matches_rfc_4122_dns_python_org_vector() {
        // RFC 4122 NAMESPACE_DNS = 6ba7b810-9dad-11d1-80b4-00c04fd430c8
        let namespace_dns: [u8; 16] = [
            0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4,
            0x30, 0xc8,
        ];
        assert_eq!(
            uuid_v5(&namespace_dns, b"python.org").to_string(),
            "886313e1-3b8a-5372-9b90-0c9aee199e5d"
        );
    }

    #[test]
    fn derive_operation_id_is_deterministic_and_domain_separated() {
        let w1 = [0x11u8; 32];
        let w2 = [0x22u8; 32];
        let a = derive_operation_id("sess-1", &w1, "msg-1");
        let b = derive_operation_id("sess-1", &w1, "msg-1");
        assert_eq!(a, b);
        let parsed = uuid::Uuid::parse_str(&a).unwrap();
        assert_eq!(parsed.to_string(), a);
        assert_eq!(parsed.get_version_num(), 5);

        // Changing any input changes the derived UUID.
        assert_ne!(a, derive_operation_id("sess-2", &w1, "msg-1"));
        assert_ne!(a, derive_operation_id("sess-1", &w2, "msg-1"));
        assert_ne!(a, derive_operation_id("sess-1", &w1, "msg-2"));
    }
}
