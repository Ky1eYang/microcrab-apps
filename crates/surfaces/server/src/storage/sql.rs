//! Pragmatic shared SQL layer across `sqlite/` and `postgres/`.
//!
//! Shares canonical enum/digest codecs, pure row-to-DTO constructors, and 30-table query
//! constants/templates while keeping SQLite's single-writer queue and PostgreSQL's pool,
//! explicit `FOR UPDATE`/`FOR SHARE` lock ordering, conflict-winner convergence, and
//! uncertain-commit recovery database-native.

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
pub(crate) mod codecs;
#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
pub(crate) mod queries;
#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
pub(crate) mod rows;
