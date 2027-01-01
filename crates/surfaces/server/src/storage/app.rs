//! Single authoritative storage handle per Server namespace.
//!
//! Server opens exactly one `AppStorage` instance (`File`, `Sqlite`, or `Postgres`)
//! and routes all domain stores, journals, streams, credentials and dashboard
//! projections through it. No secondary database connection or side-channel file
//! store is permitted for durable Session state.

use crate::storage::domain::ports::StorageInstance;
use microcrab_storage::ir::StoreResult;
use std::path::Path;
use std::sync::Arc;

/// Supertrait satisfied by every Apps-owned durable instance.
pub trait AppStorageBackend: StorageInstance + super::recovery::RecoveryPort + 'static {}

impl<T> AppStorageBackend for T where T: StorageInstance + super::recovery::RecoveryPort + 'static {}

/// Explicit PostgreSQL instance configuration (never logs credentials or URL).
#[derive(Clone)]
pub struct PostgresOpenOptions {
    pub url: String,
    pub schema: String,
    pub namespace: String,
    pub frame_cap: usize,
    pub max_conns: usize,
    pub read_only: bool,
}

impl std::fmt::Debug for PostgresOpenOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresOpenOptions")
            .field("url", &"<redacted>")
            .field("schema", &self.schema)
            .field("namespace", &self.namespace)
            .field("frame_cap", &self.frame_cap)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Shared cloneable handle to the single active storage authority for a namespace.
#[derive(Clone)]
pub struct AppStorage {
    inner: Arc<dyn AppStorageBackend>,
    namespace: String,
    read_only: bool,
}

impl AppStorage {
    pub fn from_backend(
        backend: Arc<dyn AppStorageBackend>,
        namespace: impl Into<String>,
        read_only: bool,
    ) -> Self {
        Self {
            inner: backend,
            namespace: namespace.into(),
            read_only,
        }
    }

    pub fn backend(&self) -> &Arc<dyn AppStorageBackend> {
        &self.inner
    }

    pub fn runtime_port(&self) -> Arc<dyn microcrab_storage::ir::RuntimeStoragePort> {
        self.inner.clone()
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn open_memory(namespace: impl Into<String>, frame_cap: usize) -> Self {
        let ns = namespace.into();
        let inst = super::kernel::MemoryAppStorage::new(ns.clone(), frame_cap);
        Self::from_backend(Arc::new(inst), ns, false)
    }

    #[cfg(feature = "storage-file")]
    pub fn open_file(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst = super::file::FileStorageInstance::open(root, ns.clone(), frame_cap)?;
        Ok(Self::from_backend(Arc::new(inst), ns, false))
    }

    #[cfg(feature = "storage-file")]
    pub fn open_file_readonly(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst = super::file::FileStorageInstance::open_readonly(root, ns.clone(), frame_cap)?;
        Ok(Self::from_backend(Arc::new(inst), ns, true))
    }

    #[cfg(feature = "storage-file")]
    pub fn open_file_managed(
        root: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: &super::binding::TargetReceipt,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst = super::file::FileStorageInstance::open_managed(
            root,
            ns.clone(),
            frame_cap,
            expected_binding,
        )?;
        Ok(Self::from_backend(Arc::new(inst), ns, false))
    }

    #[cfg(feature = "storage-sqlite")]
    pub fn open_sqlite(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst = super::sqlite::SqliteStorageInstance::open(db_path, ns.clone(), frame_cap)?;
        Ok(Self::from_backend(Arc::new(inst), ns, false))
    }

    #[cfg(feature = "storage-sqlite")]
    pub fn open_sqlite_managed(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
        expected_binding: &super::binding::TargetReceipt,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst = super::sqlite::SqliteStorageInstance::open_managed(
            db_path,
            ns.clone(),
            frame_cap,
            expected_binding,
        )?;
        Ok(Self::from_backend(Arc::new(inst), ns, false))
    }

    #[cfg(feature = "storage-sqlite")]
    pub fn open_sqlite_readonly(
        db_path: impl AsRef<Path>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let ns = namespace.into();
        let inst =
            super::sqlite::SqliteStorageInstance::open_readonly(db_path, ns.clone(), frame_cap)?;
        Ok(Self::from_backend(Arc::new(inst), ns, true))
    }

    #[cfg(feature = "storage-postgres")]
    pub async fn open_postgres(options: PostgresOpenOptions) -> StoreResult<Self> {
        let ns = options.namespace.clone();
        let ro = options.read_only;
        let inst = if ro {
            super::postgres::PostgresStorageInstance::open_readonly(
                options.url,
                options.schema,
                options.namespace,
                options.frame_cap,
            )
            .await?
        } else {
            super::postgres::PostgresStorageInstance::open(
                options.url,
                options.schema,
                options.namespace,
                options.frame_cap,
                options.max_conns,
            )
            .await?
        };
        Ok(Self::from_backend(Arc::new(inst), ns, ro))
    }

    #[cfg(feature = "storage-postgres")]
    pub async fn open_postgres_managed(
        options: PostgresOpenOptions,
        expected_binding: &super::binding::TargetReceipt,
    ) -> StoreResult<Self> {
        if options.read_only {
            return Err(microcrab_storage::ir::StoreError::InvalidInput(
                "managed postgres open requires read_only = false".into(),
            ));
        }
        let ns = options.namespace.clone();
        let inst = super::postgres::PostgresStorageInstance::open_managed(
            options.url,
            options.schema,
            options.namespace,
            options.frame_cap,
            options.max_conns,
            expected_binding,
        )
        .await?;
        Ok(Self::from_backend(Arc::new(inst), ns, false))
    }

    pub async fn drain(&self) -> StoreResult<()> {
        self.inner.drain().await
    }
}
