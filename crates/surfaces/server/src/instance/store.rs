mod auth;
mod catalog;
mod ops;
mod schema;
mod setup;

pub(crate) use auth::{ActingAdmin, LocalAccountRecord, OidcGroupPolicyRecord, local_issuer};
pub(crate) use catalog::{SharedAgentRecord, SharedProviderRecord};
pub(crate) use ops::{
    InstallationSnapshot, InstanceLimitsRecord, InstanceSettingsRecord, receipt_payload_hash,
};
pub(crate) use schema::{SCHEMA_VERSION, prepare};
pub(crate) use setup::SetupDraftRecord;

use crate::{
    config::{self, ConfigError},
    deployment::{DeploymentGuard, HOST_NAMESPACE, INSTANCE, LOCK},
};
use microcrab_app_bootstrap::fs::{ensure_ordinary_dir, ordinary_file, sync_dir};
use rusqlite::{Connection, OpenFlags};
use schema::{
    BUSY_TIMEOUT, INSTANCE_JOURNAL, INSTANCE_WAL_SIDECARS, RUNTIME_ENTRIES, create,
    inspect_or_migrate,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ManagedPaths {
    pub work_dir: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub frontend_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BindingStatus {
    Prepared,
    Bound,
    Active,
}

impl BindingStatus {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Bound => "bound",
            Self::Active => "active",
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceBindingRecord {
    pub revision: i64,
    pub installation_id: Uuid,
    pub operation_id: Uuid,
    pub binding_id: Uuid,
    pub backend_kind: String,
    pub target_json: String,
    pub secret_ref: Option<String>,
    pub namespace: String,
    pub status: BindingStatus,
    pub created_at_ms: i64,
}

fn recovery(code: &'static str) -> ConfigError {
    ConfigError::new("instance_recovery", code)
}

fn filesystem(e: io::Error) -> ConfigError {
    ConfigError::io_source("instance_filesystem", &e)
}

fn database(e: rusqlite::Error) -> ConfigError {
    // SQLite messages can contain paths, SQL and values from the rejected file.
    let reason = match e {
        rusqlite::Error::SqliteFailure(code, _) => {
            format!("{:?} ({})", code.code, code.extended_code)
        }
        rusqlite::Error::QueryReturnedNoRows => return recovery("missing_installation"),
        _ => return recovery("inconsistent_instance_record"),
    };
    ConfigError::with_cause("instance_recovery", "sqlite_failure", &reason)
}

fn uuid_from_blob(bytes: &[u8]) -> Result<Uuid, ConfigError> {
    let arr: [u8; 16] = bytes
        .try_into()
        .map_err(|_| recovery("inconsistent_instance_record"))?;
    let id = Uuid::from_bytes(arr);
    if id.is_nil() {
        return Err(recovery("inconsistent_instance_record"));
    }
    Ok(id)
}

pub(crate) struct InstanceStore {
    _guard: DeploymentGuard,
    data_dir: PathBuf,
    startup_dir: PathBuf,
    frontend_dir: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    path: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    installation_id: Uuid,
    phase: &'static str,
}

impl InstanceStore {
    pub(crate) fn open_or_create(paths: &ManagedPaths) -> Result<Self, ConfigError> {
        fs::create_dir_all(&paths.work_dir).map_err(filesystem)?;
        let startup = paths.work_dir.canonicalize().map_err(filesystem)?;
        let public = match &paths.frontend_dir {
            Some(dir) if dir.is_absolute() => dir.clone(),
            Some(dir) => startup.join(dir),
            None => startup.join(config::frontend_dir()),
        };
        // The static tree is optional for a non-listening launch. Never follow a
        // link to a missing private directory that will be created below.
        match ensure_ordinary_dir(&public, false) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(filesystem(e)),
        }
        let root_raw = match &paths.data_dir {
            Some(dir) if dir.is_absolute() => dir.clone(),
            Some(dir) => startup.join(dir),
            None => startup.join(config::data_dir()),
        };
        ensure_ordinary_dir(&root_raw, true).map_err(filesystem)?;
        let root = root_raw.canonicalize().map_err(filesystem)?;
        if public.try_exists().map_err(filesystem)? {
            let public = public.canonicalize().map_err(filesystem)?;
            if root.starts_with(&public) || public.starts_with(&root) {
                return Err(ConfigError::new("instance", "private_static_overlap"));
            }
        }
        let guard = DeploymentGuard::lock_root(&root).map_err(|e| {
            if e.kind() == io::ErrorKind::WouldBlock {
                ConfigError::new("instance", "root_in_use")
            } else {
                filesystem(e)
            }
        })?;
        match fs::symlink_metadata(startup.join(".micro-crab")) {
            Ok(_) => return Err(recovery("retired_private_root")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(filesystem(e)),
        }

        let path = root.join(INSTANCE);
        let exists = ordinary_file(&path)
            .map_err(|e| {
                ConfigError::with_cause(
                    "instance_recovery",
                    "instance_not_readable_as_regular_file",
                    &filesystem(e).cause,
                )
            })?
            .is_some();
        let namespace = guard.check_namespace(&root, &startup).map_err(|e| {
            ConfigError::with_cause(
                "instance_recovery",
                "host_namespace_conflict",
                &filesystem(e).cause,
            )
        })?;
        let mut file_store = false;
        let mut sqlite = false;
        let mut sidecar = false;
        let mut has_instance_journal = false;
        for entry in fs::read_dir(&root).map_err(filesystem)? {
            let name = entry.map_err(filesystem)?.file_name();
            match name.to_str() {
                Some(LOCK | INSTANCE | HOST_NAMESPACE) => (),
                Some("config.jsonc" | "config.json") => {
                    return Err(recovery("declarative_configuration_present"));
                }
                Some(name) if INSTANCE_WAL_SIDECARS.contains(&name) => {
                    return Err(recovery("unfinished_instance_transaction"));
                }
                Some(INSTANCE_JOURNAL) => {
                    if !exists {
                        return Err(recovery("unfinished_instance_transaction"));
                    }
                    let journal = root.join(INSTANCE_JOURNAL);
                    if ordinary_file(&journal).map_err(filesystem)?.is_none() {
                        return Err(recovery("unfinished_instance_transaction"));
                    }
                    has_instance_journal = true;
                }
                Some("storage") => file_store = true,
                Some("storage.sqlite") => sqlite = true,
                Some("storage.sqlite-wal" | "storage.sqlite-shm" | "storage.sqlite-journal") => {
                    sidecar = true
                }
                Some(name) if exists && RUNTIME_ENTRIES.contains(&name) => (),
                _ => return Err(recovery("unexpected_private_state")),
            }
        }
        if sidecar && !sqlite {
            return Err(recovery("orphaned_business_sidecar"));
        }
        if sqlite && file_store {
            return Err(recovery("mixed_business_stores"));
        }
        let business = namespace || file_store || sqlite;
        let marked = guard.has_managed_marker().map_err(|e| {
            ConfigError::with_cause(
                "instance_recovery",
                "managed_marker_unreadable",
                &filesystem(e).cause,
            )
        })?;
        if marked != exists {
            return Err(recovery("incomplete_managed_root"));
        }
        if !exists {
            if business {
                return Err(recovery("missing_instance_with_business_state"));
            }
            sync_dir(&startup).map_err(filesystem)?;
            guard.mark_managed().map_err(filesystem)?;
            sync_dir(&root).map_err(filesystem)?;
            create(&root, &path, &startup)?;
        }
        let (phase, installation_id) = inspect_or_migrate(&path, &startup, has_instance_journal)?;
        if business && matches!(phase, "draft" | "configuring") {
            return Err(recovery("unexpected_business_state"));
        }
        let frontend_dir = if public.try_exists().map_err(filesystem)? {
            public.canonicalize().map_err(filesystem)?
        } else {
            public
        };
        Ok(Self {
            _guard: guard,
            data_dir: root,
            startup_dir: startup,
            frontend_dir,
            path,
            installation_id,
            phase,
        })
    }

    pub(crate) fn phase(&self) -> &'static str {
        self.phase
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn startup_dir(&self) -> &Path {
        &self.startup_dir
    }

    pub(crate) fn frontend_dir(&self) -> &Path {
        &self.frontend_dir
    }

    pub(crate) fn pin_namespace(&self) -> Result<(), ConfigError> {
        self._guard
            .pin_namespace(&self.data_dir, &self.startup_dir)
            .map_err(|e| {
                ConfigError::with_cause(
                    "instance_recovery",
                    "host_namespace_pin_failed",
                    &filesystem(e).cause,
                )
            })
    }

    pub(crate) fn current_installation(&self) -> Result<InstallationSnapshot, ConfigError> {
        let db = self.open_ro()?;
        db.query_row(
            "SELECT installation_id, revision, phase, authority_kind, authority_id, operation_id, binding_id
             FROM installation WHERE singleton = 1",
            [],
            |r| {
                let opt_uuid = |idx: usize| -> rusqlite::Result<Option<Uuid>> {
                    let bytes: Option<Vec<u8>> = r.get(idx)?;
                    Ok(bytes.and_then(|b| b.try_into().ok().map(Uuid::from_bytes)))
                };
                Ok(InstallationSnapshot {
                    installation_id: Uuid::from_bytes(r.get::<_, [u8; 16]>(0)?),
                    revision: r.get(1)?,
                    phase: r.get(2)?,
                    authority_kind: r.get(3)?,
                    authority_id: opt_uuid(4)?,
                    operation_id: opt_uuid(5)?,
                    binding_id: opt_uuid(6)?,
                })
            },
        )
        .map_err(database)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn installation_id(&self) -> Uuid {
        self.installation_id
    }

    fn open_ro(&self) -> Result<Connection, ConfigError> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(database)?;
        db.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
        db.execute_batch("PRAGMA trusted_schema=OFF;")
            .map_err(database)?;
        Ok(db)
    }

    fn open_rw(&self) -> Result<Connection, ConfigError> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(database)?;
        db.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;",
        )
        .map_err(database)?;
        Ok(db)
    }
}
