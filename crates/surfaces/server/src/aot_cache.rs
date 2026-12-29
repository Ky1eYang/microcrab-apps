//! Owner-only filesystem backing store for Wasmtime AOT component artifacts.
//!
//! Enforces `#![forbid(unsafe_code)]` compliance from the Apps workspace: all
//! unsafe `Component::deserialize` calls stay confined inside Core. This module
//! guarantees non-symlink `0700` directory ownership matching the process EUID,
//! `0600` file mode, owner UID parity via `fstat`, atomic write-and-rename,
//! bounded reads, constant-time keyed SHA-256 verification, and bounded FIFO
//! (oldest-written) eviction before any bytes are returned to Core.

use microcrab_session::runtime::wasm::{AotCacheKey, AotCacheStore};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

const MAGIC: &[u8; 8] = b"MCAOT001";
const TAG_LEN: usize = 32;
const HEADER_LEN: usize = MAGIC.len() + TAG_LEN;
const KEY_LEN: usize = 32;
const KEY_FILE: &str = ".cache-key";
pub(crate) const DEFAULT_MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

pub(crate) struct FsAotCacheStore {
    dir: PathBuf,
    expected_uid: u32,
    mac_key: [u8; 32],
    max_bytes: u64,
}

impl FsAotCacheStore {
    pub(crate) fn open(data_dir: &Path, max_bytes: u64) -> std::io::Result<Self> {
        let dir = data_dir.join("aot-cache");
        // Inspect before touching permissions so we never follow a symlink to chmod.
        match fs::symlink_metadata(&dir) {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "aot-cache path exists and is not a real directory",
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                create_private_dir(&dir)?;
            }
            Err(err) => return Err(err),
        }
        let expected_uid = probe_process_euid(&dir)?;
        set_dir_mode_private(&dir, expected_uid)?;
        verify_dir_private(&dir, expected_uid)?;
        let mac_key = load_or_create_key(&dir, expected_uid)?;
        Ok(Self {
            dir,
            expected_uid,
            mac_key,
            max_bytes,
        })
    }

    fn entry_path(&self, key: &AotCacheKey) -> PathBuf {
        self.dir.join(format!(
            "{}-{}.cwasm",
            hex_encode(&key.wasm_sha256),
            hex_encode(&key.engine_compat_sha256)
        ))
    }

    fn compute_tag(&self, key: &AotCacheKey, payload: &[u8]) -> [u8; 32] {
        // Domain-separated keyed SHA-256 (two-pass envelope with 256-bit secret key).
        let mut inner = Sha256::new();
        inner.update(MAGIC);
        inner.update(self.mac_key);
        inner.update(key.wasm_sha256);
        inner.update(key.engine_compat_sha256);
        inner.update((payload.len() as u64).to_le_bytes());
        inner.update(payload);
        let inner_digest = inner.finalize();

        let mut outer = Sha256::new();
        outer.update(self.mac_key);
        outer.update(inner_digest);
        outer.finalize().into()
    }

    /// Bounded FIFO (oldest-written) eviction over finalized `*.cwasm` files only.
    fn evict_if_needed(&self) {
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut total: u64 = 0;
        for entry in read_dir.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            // Skip dotfiles and in-flight temp files.
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("cwasm") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let len = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(len);
            entries.push((modified, len, path));
        }
        if total <= self.max_bytes {
            return;
        }
        entries.sort_by_key(|(mtime, _, _)| *mtime);
        for (_, len, path) in entries {
            if total <= self.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

impl AotCacheStore for FsAotCacheStore {
    fn load(&self, key: &AotCacheKey) -> Option<Vec<u8>> {
        if verify_dir_private(&self.dir, self.expected_uid).is_err() {
            tracing::warn!(dir = %self.dir.display(), "aot cache directory failed privacy/ownership check");
            return None;
        }
        let path = self.entry_path(key);
        let file = open_no_follow(&path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || !is_private_file(&meta, self.expected_uid) {
            tracing::warn!(path = %path.display(), "rejecting aot cache entry with unsafe mode/ownership");
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        let file_len = meta.len();
        if file_len < HEADER_LEN as u64 || file_len > self.max_bytes {
            tracing::warn!(path = %path.display(), len = file_len, max_bytes = self.max_bytes, "rejecting out-of-bounds aot cache entry");
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        let cap = usize::try_from(file_len).ok()?;
        let mut raw = Vec::with_capacity(cap);
        let limit = self.max_bytes.saturating_add(1);
        if file.take(limit).read_to_end(&mut raw).is_err()
            || raw.len() < HEADER_LEN
            || raw.len() as u64 > self.max_bytes
        {
            let _ = fs::remove_file(&path);
            return None;
        }
        if &raw[..MAGIC.len()] != MAGIC {
            let _ = fs::remove_file(&path);
            return None;
        }
        let tag = &raw[MAGIC.len()..HEADER_LEN];
        let payload = &raw[HEADER_LEN..];
        let expected = self.compute_tag(key, payload);
        if !constant_time_eq(tag, &expected) {
            tracing::warn!(path = %path.display(), "rejecting tampered aot cache entry");
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(payload.to_vec())
    }

    fn store(&self, key: &AotCacheKey, bytes: &[u8]) {
        if bytes.len().saturating_add(HEADER_LEN) as u64 > self.max_bytes {
            return;
        }
        if verify_dir_private(&self.dir, self.expected_uid).is_err() {
            return;
        }
        let dest = self.entry_path(key);
        // Dotfile without `.cwasm` extension so eviction never touches in-flight temps.
        let tmp = self.dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let tag = self.compute_tag(key, bytes);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = create_private_file(&tmp)?;
            file.write_all(MAGIC)?;
            file.write_all(&tag)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &dest)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            tracing::warn!(path = %dest.display(), %error, "failed to persist aot cache entry");
            let _ = fs::remove_file(&tmp);
            return;
        }
        self.evict_if_needed();
    }
}

fn read_validated_key(
    key_path: &Path,
    expected_uid: u32,
) -> std::io::Result<Option<[u8; KEY_LEN]>> {
    let mut file = match open_no_follow(key_path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            tracing::warn!(path = %key_path.display(), error = %err, "rejecting unreadable aot cache key; rotating");
            return Ok(None);
        }
    };
    let meta = file.metadata()?;
    if !meta.is_file() || !is_private_file(&meta, expected_uid) || meta.len() != KEY_LEN as u64 {
        tracing::warn!(
            path = %key_path.display(),
            len = meta.len(),
            "rejecting invalid or unsafe aot cache key; rotating"
        );
        return Ok(None);
    }
    let mut key = [0u8; KEY_LEN];
    if file.read_exact(&mut key).is_err() {
        tracing::warn!(path = %key_path.display(), "short read on aot cache key; rotating");
        return Ok(None);
    }
    Ok(Some(key))
}

fn load_or_create_key(dir: &Path, expected_uid: u32) -> std::io::Result<[u8; KEY_LEN]> {
    let key_path = dir.join(KEY_FILE);
    let existed = fs::symlink_metadata(&key_path).is_ok();
    if let Some(existing) = read_validated_key(&key_path, expected_uid)? {
        return Ok(existing);
    }
    let mut key = [0u8; KEY_LEN];
    getrandom::fill(&mut key)
        .map_err(|e| std::io::Error::other(format!("random key generation failed: {e}")))?;
    let tmp = dir.join(format!(
        ".tmp-key-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = create_private_file(&tmp)?;
        file.write_all(&key)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if existed {
        // Explicitly replacing a rejected/corrupt/unsafe key.
        if let Err(err) = fs::rename(&tmp, &key_path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        return Ok(key);
    }
    // Race-free creation: hard-link fails with AlreadyExists if another caller won.
    match fs::hard_link(&tmp, &key_path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(key)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            read_validated_key(&key_path, expected_uid)?.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "concurrently created aot cache key failed validation",
                )
            })
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).create(dir)
}

/// Determine the current process effective UID in 100% safe Unix Rust via a
/// newly created private probe file (`st_uid` is always the creator's EUID).
#[cfg(unix)]
fn probe_process_euid(dir: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    let probe_path = dir.join(format!(
        ".euid-probe-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let file = create_private_file(&probe_path)?;
    let uid = file.metadata().map(|m| m.uid());
    drop(file);
    let _ = fs::remove_file(&probe_path);
    uid
}

#[cfg(not(unix))]
fn probe_process_euid(_dir: &Path) -> std::io::Result<u32> {
    Ok(0)
}

#[cfg(unix)]
fn set_dir_mode_private(dir: &Path, expected_uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() || meta.uid() != expected_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "aot-cache directory must be a non-symlink owned by the server process EUID",
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_dir_mode_private(_dir: &Path, _expected_uid: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn verify_dir_private(dir: &Path, expected_uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir()
        || meta.uid() != expected_uid
        || (meta.permissions().mode() & 0o077 != 0)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "aot-cache directory must be a non-symlink owned by the server EUID with mode 0700",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_dir_private(dir: &Path, _expected_uid: u32) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "aot-cache directory must not be a symlink",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn is_private_file(meta: &fs::Metadata, expected_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    meta.uid() == expected_uid && (meta.permissions().mode() & 0o077 == 0)
}

#[cfg(not(unix))]
fn is_private_file(_meta: &fs::Metadata, _expected_uid: u32) -> bool {
    true
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k"
        )
    ))]
    const O_NOFOLLOW: i32 = 0x00008000;
    #[cfg(all(
        target_os = "linux",
        not(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k"
        ))
    ))]
    const O_NOFOLLOW: i32 = 0x00020000;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    const O_NOFOLLOW: i32 = 0x00000100;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    )))]
    const O_NOFOLLOW: i32 = 0;

    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "aot cache entry must be a regular file",
        ));
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "aot cache entry must be a regular file",
        ));
    }
    OpenOptions::new().read(true).open(path)
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_key(seed: u8) -> AotCacheKey {
        AotCacheKey {
            wasm_sha256: [seed; 32],
            engine_compat_sha256: [seed.wrapping_add(1); 32],
        }
    }

    #[test]
    fn round_trip_tamper_wrong_key_oversized_and_fifo_eviction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FsAotCacheStore::open(dir.path(), 512).expect("open store");
        let key = sample_key(1);
        let payload = b"compiled-cwasm-payload".to_vec();

        store.store(&key, &payload);
        assert_eq!(store.load(&key).as_deref(), Some(payload.as_slice()));

        // Wrong key misses cleanly.
        assert!(store.load(&sample_key(9)).is_none());

        // Flipped byte fails authentication and deletes entry.
        let path = store.entry_path(&key);
        let mut raw = fs::read(&path).expect("read entry");
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        fs::write(&path, &raw).expect("write tampered");
        assert!(store.load(&key).is_none());
        assert!(!path.exists(), "tampered entry must be deleted");

        // Oversized entry (> max_bytes) rejected and deleted without unbounded read.
        let big_key = sample_key(2);
        let big_path = store.entry_path(&big_key);
        let mut big = create_private_file(&big_path).expect("create big");
        big.write_all(&vec![0u8; 600]).expect("write big");
        drop(big);
        assert!(store.load(&big_key).is_none());
        assert!(!big_path.exists(), "oversized entry must be deleted");

        // Wrong permissions (0644) rejected on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            store.store(&key, &payload);
            let p = store.entry_path(&key);
            fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            assert!(store.load(&key).is_none());
            assert!(!p.exists(), "world-readable entry must be deleted");
        }

        // Verify FIFO eviction trims oldest-written entries to stay <= max_bytes (512 B).
        let k1 = sample_key(10);
        let k2 = sample_key(20);
        let k3 = sample_key(30);
        let chunk = vec![0x42u8; 200]; // 240 B framed each; 3 entries = 720 B > 512 B.
        store.store(&k1, &chunk);
        std::thread::sleep(Duration::from_millis(20));
        store.store(&k2, &chunk);
        std::thread::sleep(Duration::from_millis(20));
        store.store(&k3, &chunk);
        assert!(store.load(&k1).is_none(), "oldest entry evicted");
        assert!(store.load(&k2).is_some(), "recent entry retained");
        assert!(store.load(&k3).is_some(), "newest entry retained");
    }

    #[cfg(unix)]
    #[test]
    fn enforces_0700_dir_0600_files_and_rejects_symlink_dir() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FsAotCacheStore::open(dir.path(), DEFAULT_MAX_CACHE_BYTES).expect("open");
        let key = sample_key(7);
        store.store(&key, b"data");

        let dmode = fs::symlink_metadata(&store.dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dmode, 0o700);
        let fmode = fs::symlink_metadata(store.entry_path(&key))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(fmode, 0o600);
        let kmode = fs::symlink_metadata(store.dir.join(KEY_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(kmode, 0o600);

        // Symlinked aot-cache directory must be rejected without modifying target mode.
        let parent = tempfile::tempdir().expect("parent");
        let target = tempfile::tempdir().expect("target");
        fs::set_permissions(target.path(), fs::Permissions::from_mode(0o755)).unwrap();
        symlink(target.path(), parent.path().join("aot-cache")).unwrap();
        assert!(FsAotCacheStore::open(parent.path(), DEFAULT_MAX_CACHE_BYTES).is_err());
        let tmode = fs::symlink_metadata(target.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            tmode, 0o755,
            "symlink target permissions must not be touched"
        );
    }
}
