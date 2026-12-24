//! Apps-owned durable storage adapters implementing `microcrab_storage::ir` contracts.
//!
//! Phase 2 introduces the single 30-table schema dictionary shared by SQLite and
//! PostgreSQL (`schema`), plus bounded content framing/validation helpers (`content`).
//! Subsequent phases attach the SQLite/File runtime instance (Phase 3), PostgreSQL
//! parity adapter (Phase 4), and Server cutover (Phase 5).

pub mod app;
pub mod content;
pub mod domain;
#[cfg(feature = "storage-file")]
pub mod file;
pub mod kernel;
pub mod orchestrator;
#[cfg(feature = "storage-postgres")]
pub mod postgres;
pub mod schema;
pub mod sql;
pub mod recovery;
#[cfg(feature = "storage-sqlite")]
pub mod sqlite;
pub mod usage_bridge;
#[cfg(test)]
mod acceptance_tests;
#[cfg(test)]
mod journal_frame_tests;
#[cfg(test)]
mod load_metrics;
#[cfg(test)]
mod tests;
