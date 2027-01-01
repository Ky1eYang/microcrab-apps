//! The writer owns the in-memory WAL view until its final clone is gone.
//! Read-only handles own independent snapshots, so pin their content across
//! compaction and deletion. Locks use stable files, never replaced meta.json.
use microcrab_storage::ir::{StoreError, StoreResult};
use std::fs::{File, OpenOptions};
use std::path::Path;

const WRITER: &str = ".writer.lock";
const READERS: &str = ".readers.lock";

fn open_guard(root: &Path, name: &str, create: bool) -> StoreResult<File> {
    OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .truncate(false)
        .open(root.join(name))
        .map_err(|e| StoreError::Unavailable(format!("open File storage guard {name}: {e}")))
}

pub(super) fn writer(root: &Path) -> StoreResult<File> {
    // Reject a symlink/non-directory root or foreign nonempty directory before creating any sidecar.
    // An interrupted lock acquisition may leave just our two guard files.
    let io = |e: std::io::Error| StoreError::Unavailable(format!("inspect File storage root: {e}"));
    match std::fs::symlink_metadata(root) {
        Ok(m) if !m.is_dir() => {
            return Err(StoreError::Unsupported(
                "file storage root is not a directory".into(),
            ));
        }
        Ok(_) => {
            let has_meta = match std::fs::symlink_metadata(root.join("meta.json")) {
                Ok(m) if m.is_file() => true,
                Ok(_) => {
                    return Err(StoreError::Unsupported(
                        "file storage meta.json is not a regular file".into(),
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(io(e)),
            };
            if !has_meta {
                for item in std::fs::read_dir(root).map_err(io)? {
                    let entry = item.map_err(io)?;
                    if !matches!(entry.file_name().to_str(), Some(WRITER | READERS))
                        || !entry.file_type().map_err(io)?.is_file()
                    {
                        return Err(StoreError::Unsupported(
                            "non-empty directory without meta.json; refusing to overwrite".into(),
                        ));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    std::fs::create_dir_all(root)
        .map_err(|e| StoreError::Unavailable(format!("create File storage root: {e}")))?;
    let file = open_guard(root, WRITER, true)?;
    file.try_lock()
        .map_err(|e| StoreError::Unavailable(format!("acquire File writer lease: {e}")))?;
    open_guard(root, READERS, true)?;
    Ok(file)
}

pub(super) fn reader(root: &Path) -> StoreResult<File> {
    let file = open_guard(root, READERS, false)?;
    file.try_lock_shared()
        .map_err(|e| StoreError::Unavailable(format!("pin File reader generation: {e}")))?;
    Ok(file)
}

pub(super) fn collection(root: &Path) -> StoreResult<File> {
    let file = open_guard(root, READERS, true)?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => {
            StoreError::Pending("read-only File generation still pinned".into())
        }
        std::fs::TryLockError::Error(e) => {
            StoreError::Unavailable(format!("fence File collection: {e}"))
        }
    })?;
    Ok(file)
}
