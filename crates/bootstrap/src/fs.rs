//! Safe filesystem primitives shared across Apps crates.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Reject symbolic links and Windows reparse points (junctions, symlinks).
pub fn is_symlink_or_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

/// Inspect `path` without following links. Returns `Ok(None)` when absent.
pub fn ordinary_file(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_symlink_or_reparse(&metadata) || !metadata.is_file() {
                return Err(io::Error::other("target path must be an ordinary file"));
            }
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Ensure `path` is an ordinary directory (creating one level when `create` is true).
pub fn ensure_ordinary_dir(path: &Path, create: bool) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_symlink_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(io::Error::other("target directory must not be a link"));
            }
            Ok(())
        }
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => fs::create_dir(path),
        Err(error) => Err(error),
    }
}

/// Write `bytes` atomically via a unique synced sibling file and rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, false, |file| file.write_all(bytes))
}

/// Write `bytes` atomically with `0o600` mode on Unix for credential-bearing files.
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, true, |file| file.write_all(bytes))
}

/// Sync parent directory metadata on Unix after durable creation/rename.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Stream into a synced unique sibling file (`0o600` on Unix if `private`) and atomically rename.
pub fn write_atomic_with<E>(
    path: &Path,
    private: bool,
    write: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E>
where
    E: From<io::Error>,
{
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("atomic target path requires parent directory"))?;
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp: PathBuf = parent.join(format!(
        ".{stem}.{}.{}.tmp",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), E> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut file = options.open(&temp)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        sync_dir(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_file_and_dir_accept_normal_entries_and_reject_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("item.txt");
        assert!(ordinary_file(&file).unwrap().is_none());
        write_atomic(&file, b"hello").unwrap();
        assert_eq!(ordinary_file(&file).unwrap().unwrap().len(), 5);
        assert!(ensure_ordinary_dir(dir.path(), false).is_ok());

        let nested = dir.path().join("sub");
        assert!(ensure_ordinary_dir(&nested, false).is_err());
        ensure_ordinary_dir(&nested, true).unwrap();
        assert!(nested.is_dir());
        assert!(ordinary_file(&nested).is_err());
        assert!(ensure_ordinary_dir(&file, false).is_err());
    }

    #[test]
    fn write_atomic_overwrites_and_cleans_up_temp_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.json");
        write_atomic(&target, b"v1").unwrap();
        write_atomic_private(&target, b"v2").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2");

        let fail: io::Result<()> =
            write_atomic_with(&target, false, |_| Err(io::Error::other("aborted")));
        assert!(fail.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"v2");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
