//! Apps-owned durable storage adapters implementing `microcrab_storage::ir` contracts.
//!
//! Shares a single 30-table schema dictionary across SQLite and PostgreSQL (`schema`),
//! bounded content framing/validation (`content`), domain orchestration (`orchestrator`),
//! and the active `File`, `Sqlite`, or `Postgres` runtime authority (`app`).

pub mod app;
pub mod binding;
pub mod content;
pub mod domain;
#[cfg(feature = "storage-file")]
pub mod file;
#[cfg(test)]
mod journal_frame_tests;
pub mod kernel;
#[cfg(test)]
mod load_metrics;
pub mod orchestrator;
#[cfg(feature = "storage-postgres")]
pub mod postgres;
pub mod recovery;
pub mod schema;
pub mod sql;
#[cfg(feature = "storage-sqlite")]
pub mod sqlite;
#[cfg(test)]
mod tests;
pub mod usage_bridge;
