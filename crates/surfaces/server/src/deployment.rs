//! One deployment owns persisted sessions and their startup Host namespace.
//! A namespace marker rejects old project-relative histories instead of applying
//! their snapshots to a different directory. The deployment lock covers admission.
use microcrab_app_bootstrap::fs::ordinary_file;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
};
pub(crate) const LOCK: &str = ".server.lock";
pub(crate) const INSTANCE: &str = "instance.sqlite";
pub(crate) const INSTANCE_SIDECARS: [&str; 3] = [
    "instance.sqlite-journal",
    "instance.sqlite-wal",
    "instance.sqlite-shm",
];
pub(crate) const HOST_NAMESPACE: &str = ".host-namespace.json";
const MANAGED: &[u8] = b"microcrab-managed-v1\n";

pub(crate) fn require_declarative_root(directory: &Path) -> Result<(), Error> {
    for name in std::iter::once(INSTANCE).chain(INSTANCE_SIDECARS) {
        if ordinary_file(&directory.join(name))?.is_some() {
            return Err(Error::other(
                "managed instance cannot use declarative startup",
            ));
        }
    }
    Ok(())
}

pub(crate) struct DeploymentGuard {
    file: File,
}
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Namespace {
    version: u32,
    startup: PathBuf,
}
impl DeploymentGuard {
    #[cfg(test)]
    pub(crate) fn acquire(directory: &Path, startup: &Path) -> Result<Self, Error> {
        let guard = Self::acquire_ownership(directory)?;
        guard.pin_namespace(directory, startup)?;
        Ok(guard)
    }

    /// Direct Manager embeddings own their namespace policy, but may not share
    /// a data root concurrently with any other Manager or Server application.
    pub(crate) fn acquire_ownership(directory: &Path) -> Result<Self, Error> {
        std::fs::create_dir_all(directory)?;
        let guard = Self::lock_root(directory)?;
        if guard.has_managed_marker()? {
            return Err(Error::other("managed data root requires managed startup"));
        }
        require_declarative_root(directory)?;
        Ok(guard)
    }

    /// A non-secret tombstone survives loss of the database. It grants no
    /// authority and never identifies an installation or selects a revision.
    pub(crate) fn has_managed_marker(&self) -> Result<bool, Error> {
        use std::io::{Read, Seek};
        let len = self.file.metadata()?.len();
        if len == 0 {
            return Ok(false);
        }
        let mut tag = [0; MANAGED.len()];
        if len == tag.len() as u64 {
            (&self.file).rewind()?;
            (&self.file).read_exact(&mut tag)?;
            if tag == MANAGED {
                return Ok(true);
            }
        }
        Err(Error::new(
            ErrorKind::InvalidData,
            "unexpected deployment lock contents",
        ))
    }

    #[cfg(feature = "storage-sqlite")]
    pub(crate) fn mark_managed(&self) -> Result<(), Error> {
        use std::io::Write;
        (&self.file).write_all(MANAGED)?;
        self.file.sync_all()
    }

    pub(crate) fn lock_root(directory: &Path) -> Result<Self, Error> {
        let path = directory.join(LOCK);
        ordinary_file(&path)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::new(
                ErrorKind::WouldBlock,
                "server data directory is already in use",
            ),
            std::fs::TryLockError::Error(source) => source,
        })?;
        Ok(Self { file })
    }
    pub(crate) fn check_namespace(&self, directory: &Path, startup: &Path) -> Result<bool, Error> {
        let marker = directory.join(HOST_NAMESPACE);
        if ordinary_file(&marker)?.is_none() {
            return Ok(false);
        }
        let actual: Namespace = serde_json::from_slice(&std::fs::read(marker)?)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid Host namespace marker"))?;
        if actual.version != 1 || actual.startup != startup.canonicalize()? {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "persisted Host namespace differs from startup directory",
            ));
        }
        Ok(true)
    }

    pub(crate) fn pin_namespace(&self, directory: &Path, startup: &Path) -> Result<(), Error> {
        if self.check_namespace(directory, startup)? {
            return Ok(());
        }
        publish_namespace(directory, startup)
    }
}
fn publish_namespace(directory: &Path, startup: &Path) -> Result<(), Error> {
    let expected = Namespace {
        version: 1,
        startup: startup.canonicalize()?,
    };
    let marker = directory.join(HOST_NAMESPACE);
    for name in ["directory", "sessions"] {
        let path = directory.join(name);
        if path.exists() && std::fs::read_dir(path)?.next().is_some() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "legacy session storage requires explicit namespace migration",
            ));
        }
    }
    if directory.join("storage.sqlite").exists() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "legacy SQLite storage requires explicit namespace migration",
        ));
    }
    // The deployment lock excludes another writer. Publish only a synced complete
    // marker; an interrupted pre-publication write leaves no admitted history.
    let bytes = serde_json::to_vec(&expected).map_err(Error::other)?;
    microcrab_app_bootstrap::fs::write_atomic(&marker, &bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deployment_lock_prevents_two_live_session_owners_and_releases_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let first = DeploymentGuard::acquire(directory.path(), directory.path()).unwrap();
        assert!(DeploymentGuard::acquire(directory.path(), directory.path()).is_err());
        drop(first);
        assert!(DeploymentGuard::acquire(directory.path(), directory.path()).is_ok());
    }
    #[test]
    fn persisted_namespace_cannot_be_reinterpreted_at_a_different_root() {
        let data = tempfile::tempdir().unwrap();
        let original = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        drop(DeploymentGuard::acquire(data.path(), original.path()).unwrap());
        std::fs::create_dir_all(data.path().join("sessions")).unwrap();
        std::fs::write(data.path().join("sessions/history"), b"retained").unwrap();
        assert!(DeploymentGuard::acquire(data.path(), other.path()).is_err());
        assert_eq!(
            std::fs::read(data.path().join("sessions/history")).unwrap(),
            b"retained"
        );
        assert!(DeploymentGuard::acquire(data.path(), original.path()).is_ok());
    }
    #[test]
    fn legacy_history_is_refused_before_creating_a_namespace_marker() {
        for sqlite in [false, true] {
            let data = tempfile::tempdir().unwrap();
            if sqlite {
                std::fs::write(data.path().join("storage.sqlite"), b"legacy").unwrap();
            } else {
                std::fs::create_dir_all(data.path().join("sessions")).unwrap();
                std::fs::write(data.path().join("sessions/history"), b"legacy").unwrap();
            }
            assert!(DeploymentGuard::acquire(data.path(), data.path()).is_err());
            assert!(!data.path().join(".host-namespace.json").exists());
        }
    }
}
