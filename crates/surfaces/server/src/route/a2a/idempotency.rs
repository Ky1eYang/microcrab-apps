//! The UUID names a send. A distinct SHA-256 digest binds the original ordered
//! parts, including boundaries which disappear from the LF-joined model text.
use microcrab_session::state::communication::inbox::{ExternalInputBinding, ExternalOperationMode};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use uuid::{Builder, Uuid};

const NAMESPACE: Uuid = Uuid::from_u128(0x9b2e8c406f1a4d3b8e5c1a2b3c4d5e6f);

pub(super) fn canonical(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}

pub(super) fn valid_message_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn sized(hash: &mut impl Digest, text: &str) {
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
}

pub(super) fn derived(session: &str, witness: &[u8; 32], message: &str) -> String {
    let mut hash = Sha1::new();
    hash.update(NAMESPACE.as_bytes());
    sized(&mut hash, session);
    hash.update(witness);
    sized(&mut hash, message);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    Builder::from_sha1_bytes(bytes).into_uuid().to_string()
}

pub(super) fn binding(
    explicit: bool,
    message: String,
    parts: &[String],
) -> Result<ExternalInputBinding, microcrab_session::Error> {
    let mode = if explicit {
        ExternalOperationMode::Explicit
    } else {
        ExternalOperationMode::Derived
    };
    let mut hash = Sha256::new();
    hash.update(b"microcrab/a2a/text-parts/v1\0");
    hash.update((parts.len() as u64).to_be_bytes());
    for part in parts {
        sized(&mut hash, part);
    }
    ExternalInputBinding::new(mode, message, hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v5_uses_big_endian_utf8_lengths_and_exact_credential_witness() {
        assert_eq!(
            derived("s1", &[0; 32], "m1"),
            "4432931d-4a40-5207-a48b-90e01184b902"
        );
        assert_eq!(
            derived("s1", &std::array::from_fn(|i| i as u8), "a你好"),
            "688c365e-16b4-5fe7-8778-f239183950cf"
        );
    }
}
