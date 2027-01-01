//! AES-256-GCM secret keyring persisted under `<data_dir>/keys/instance-master.key`.
//! Protects secrets stored inside `instance.sqlite` against leakage into logs, APIs,
//! backups of business databases, or raw table dumps (not full-volume compromise).
use crate::config::ConfigError;
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use microcrab_app_bootstrap::fs::{ensure_ordinary_dir, ordinary_file, sync_dir};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const KEY_DIR: &str = "keys";
const MASTER_KEY_FILE: &str = "instance-master.key";
const KEY_LEN: usize = 32;
pub(crate) const NONCE_LEN: usize = 12;

pub(crate) struct SecretKeyring {
    installation_id: Uuid,
    master_key: Zeroizing<[u8; KEY_LEN]>,
}

impl std::fmt::Debug for SecretKeyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKeyring")
            .field("installation_id", &self.installation_id)
            .field("master_key", &"[REDACTED]")
            .finish()
    }
}

fn secret_err(code: &'static str) -> ConfigError {
    ConfigError::new("instance_secrets", code)
}

fn io_err(code: &'static str, error: io::Error) -> ConfigError {
    ConfigError::with_cause(
        "instance_secrets",
        code,
        &ConfigError::io_source("instance_secrets", &error).cause,
    )
}

impl SecretKeyring {
    /// Open or atomically initialize the 32-byte instance master key under `<data_dir>/keys`.
    /// Rejects symlinks and wrong-length key files instead of overwriting them.
    pub(crate) fn open_or_create(
        data_dir: &Path,
        installation_id: Uuid,
    ) -> Result<Self, ConfigError> {
        if installation_id.is_nil() {
            return Err(secret_err("invalid_installation_id"));
        }
        let keys_dir = data_dir.join(KEY_DIR);
        ensure_ordinary_dir(&keys_dir, true).map_err(|e| io_err("keys_dir_unavailable", e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| io_err("keys_dir_permissions_failed", e))?;
        }
        let key_path = keys_dir.join(MASTER_KEY_FILE);
        if ordinary_file(&key_path)
            .map_err(|e| io_err("master_key_invalid", e))?
            .is_some()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
                    .map_err(|e| io_err("master_key_permissions_failed", e))?;
            }
            let file = fs::File::open(&key_path).map_err(|e| io_err("master_key_unreadable", e))?;
            let mut buf = Zeroizing::new(Vec::with_capacity(KEY_LEN + 1));
            file.take((KEY_LEN + 1) as u64)
                .read_to_end(&mut buf)
                .map_err(|e| io_err("master_key_unreadable", e))?;
            if buf.len() != KEY_LEN {
                return Err(secret_err("master_key_invalid_length"));
            }
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(&buf);
            return Ok(Self {
                installation_id,
                master_key: key,
            });
        }

        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(&mut *key).map_err(|_| secret_err("entropy_unavailable"))?;
        let tmp_path = keys_dir.join(format!(".{MASTER_KEY_FILE}.{}.tmp", Uuid::new_v4()));
        {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts
                .open(&tmp_path)
                .map_err(|e| io_err("master_key_create_failed", e))?;
            if let Err(e) = file.write_all(&*key).and_then(|()| file.sync_all()) {
                let _ = fs::remove_file(&tmp_path);
                return Err(io_err("master_key_write_failed", e));
            }
        }
        // Only one creator publishes; if a peer already created the file, discard tmp and re-read.
        if let Err(e) = fs::hard_link(&tmp_path, &key_path) {
            let _ = fs::remove_file(&tmp_path);
            if e.kind() == io::ErrorKind::AlreadyExists {
                return Self::open_or_create(data_dir, installation_id);
            }
            return Err(io_err("master_key_publish_failed", e));
        }
        let _ = fs::remove_file(&tmp_path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
                .map_err(|e| io_err("master_key_permissions_failed", e))?;
        }
        sync_dir(&keys_dir).map_err(|e| io_err("keys_dir_sync_failed", e))?;
        Ok(Self {
            installation_id,
            master_key: key,
        })
    }

    fn aad(&self, secret_ref: &str, purpose: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + 1 + purpose.len() + 1 + secret_ref.len());
        out.extend_from_slice(self.installation_id.as_bytes());
        out.push(b'|');
        out.extend_from_slice(purpose.as_bytes());
        out.push(b'|');
        out.extend_from_slice(secret_ref.as_bytes());
        out
    }

    pub(crate) fn seal(
        &self,
        secret_ref: &str,
        purpose: &str,
        plaintext: &[u8],
    ) -> Result<([u8; NONCE_LEN], Vec<u8>), ConfigError> {
        if secret_ref.is_empty() || purpose.is_empty() || plaintext.is_empty() {
            return Err(secret_err("invalid_secret_input"));
        }
        let cipher = Aes256Gcm::new_from_slice(&*self.master_key)
            .map_err(|_| secret_err("cipher_init_failed"))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes).map_err(|_| secret_err("entropy_unavailable"))?;
        let nonce = Nonce::from(nonce_bytes);
        let aad = self.aad(secret_ref, purpose);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| secret_err("secret_encrypt_failed"))?;
        Ok((nonce_bytes, ciphertext))
    }

    pub(crate) fn open(
        &self,
        secret_ref: &str,
        purpose: &str,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, ConfigError> {
        if secret_ref.is_empty()
            || purpose.is_empty()
            || nonce.len() != NONCE_LEN
            || ciphertext.len() <= 16
        {
            return Err(secret_err("secret_decrypt_failed"));
        }
        let cipher = Aes256Gcm::new_from_slice(&*self.master_key)
            .map_err(|_| secret_err("cipher_init_failed"))?;
        let nonce = Nonce::try_from(nonce).map_err(|_| secret_err("secret_decrypt_failed"))?;
        let aad = self.aad(secret_ref, purpose);
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| secret_err("secret_decrypt_failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_persists_roundtrips_and_rejects_aad_or_length_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let kr = SecretKeyring::open_or_create(dir.path(), id).unwrap();
        assert!(!format!("{kr:?}").contains("0x"));
        let (nonce, ct) = kr
            .seal("sec:jwt", "jwt_secret", b"top-secret-value")
            .unwrap();
        let kr2 = SecretKeyring::open_or_create(dir.path(), id).unwrap();
        let pt = kr2.open("sec:jwt", "jwt_secret", &nonce, &ct).unwrap();
        assert_eq!(&*pt, b"top-secret-value");
        assert!(kr2.open("sec:other", "jwt_secret", &nonce, &ct).is_err());
        assert!(kr2.open("sec:jwt", "postgres_url", &nonce, &ct).is_err());
        let kr_other = SecretKeyring::open_or_create(dir.path(), Uuid::new_v4()).unwrap();
        assert!(kr_other.open("sec:jwt", "jwt_secret", &nonce, &ct).is_err());

        let bad_dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(bad_dir.path().join(KEY_DIR)).unwrap();
        fs::write(bad_dir.path().join(KEY_DIR).join(MASTER_KEY_FILE), b"short").unwrap();
        assert_eq!(
            SecretKeyring::open_or_create(bad_dir.path(), id)
                .unwrap_err()
                .code,
            "master_key_invalid_length"
        );
    }
}
