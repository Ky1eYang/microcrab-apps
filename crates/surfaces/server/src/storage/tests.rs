//! Modularized parameterized storage acceptance & regression suites.
//!
//! Covers `File`, `Sqlite`, `Memory` (via `storage::kernel::memory`), and live `Postgres`
//! (when `MICROCRAB_TEST_POSTGRES_URL` is configured at runtime).

pub(super) mod harness;
mod crash_and_host_recovery;
mod idempotency_and_owners;
mod journal_inbox_and_travel;
mod scale_and_concurrency;
mod schema_and_fences;
mod streams_display_and_dashboard;
