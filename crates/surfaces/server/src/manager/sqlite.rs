//! Shared SQLite connection initialization for Server-owned local tables.
use rusqlite::Connection;
use std::{path::Path, time::Duration};

pub(super) fn open_storage_connection(
    data_dir: &Path,
    busy_timeout: Duration,
    synchronous_full: bool,
) -> Result<Connection, rusqlite::Error> {
    let connection = Connection::open(data_dir.join("storage.sqlite"))?;
    connection.busy_timeout(busy_timeout)?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    if synchronous_full {
        connection.pragma_update(None, "synchronous", "FULL")?;
    }
    Ok(connection)
}
