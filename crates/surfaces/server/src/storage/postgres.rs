//! PostgreSQL 30-table parity adapter implementing `crate::storage::domain::ports::StorageInstance`.
//!
//! Architecture invariants (`storage_ir_relational_design.md` §6):
//! - Explicit validated schema qualification (`SET search_path TO "<schema>"`).
//! - Bounded connection pool with acquire timeout (`StoreError::ExhaustedBudget` on exhaustion).
//! - Writer epoch fencing: writable open increments `store_meta.writer_epoch`; every write
//!   transaction asserts it under `FOR SHARE` so a taken-over authority fails closed.
//! - Fresh-store bootstrap only: incompatible/mixed/unknown schemas refused before any write.

pub mod comms;
pub mod directory;
pub mod ext;
pub mod journal;
pub mod owner;

#[cfg(test)]
mod tests;

mod recovery;
use super::content::{
    ContentAssembly, DEFAULT_CHUNK_BYTES, MAX_ENCODED_FRAME_OVERHEAD, checked_chunk_count,
    prepare_content,
};
use super::schema::{Engine, SCHEMA_FORMAT_VERSION, TABLES, render_ddl};
use crate::storage::domain::directory::DirectoryPort;
use crate::storage::sql::codecs::parse_session_state;
use async_trait::async_trait;
use microcrab_storage::ir::*;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio_postgres::{Client, NoTls, Transaction, error::SqlState};

const DEFAULT_POOL_SIZE: usize = 8;
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolInner {
    url: String,
    schema: String,
    idle: Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
    closed: Arc<tokio::sync::RwLock<bool>>,
}

pub(crate) struct PooledClient {
    client: Option<Client>,
    pool: Arc<PoolInner>,
    _permit: OwnedSemaphorePermit,
    _admission: tokio::sync::OwnedRwLockReadGuard<bool>,
}

impl std::ops::Deref for PooledClient {
    type Target = Client;
    fn deref(&self) -> &Self::Target {
        self.client
            .as_ref()
            .expect("pooled client present until drop")
    }
}

impl std::ops::DerefMut for PooledClient {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.client
            .as_mut()
            .expect("pooled client present until drop")
    }
}

impl Drop for PooledClient {
    fn drop(&mut self) {
        if let Some(client) = self.client.take()
            && !client.is_closed()
            && let Ok(mut guard) = self.pool.idle.try_lock()
        {
            guard.push(client);
        }
    }
}

/// Durable PostgreSQL instance backing all 30 approved tables in an isolated schema.
#[derive(Clone)]
pub struct PostgresStorageInstance {
    pool: Arc<PoolInner>,
    namespace: String,
    writer_epoch: i64,
    frame_cap: usize,
    read_only: bool,
}

pub(crate) fn validate_pg_schema(schema: &str) -> StoreResult<()> {
    if schema.is_empty() || schema.len() > 63 {
        return Err(StoreError::InvalidInput(
            "schema name must be 1..=63 bytes".into(),
        ));
    }
    let mut chars = schema.chars();
    let Some(first) = chars.next() else {
        return Err(StoreError::InvalidInput("empty schema name".into()));
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return Err(StoreError::InvalidInput(
            "schema name must start with lowercase ASCII letter or '_'".into(),
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(StoreError::InvalidInput(
            "schema name may contain only lowercase ASCII, digits or '_'".into(),
        ));
    }
    Ok(())
}

/// Connect a single PostgreSQL client and pin `search_path` to `schema`.
///
/// Transport security: uses `NoTls`, so this adapter is restricted to trusted
/// loopback/local/VPN deployments unless TLS transport is configured explicitly.
async fn connect_one(url: &str, schema: &str) -> StoreResult<Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .map_err(|e| StoreError::Unavailable(format!("postgres connect failed: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("SET search_path TO \"{schema}\""))
        .await
        .map_err(map_pg_err)?;
    Ok(client)
}

impl PostgresStorageInstance {
    /// Open or bootstrap a fresh writable 30-table PostgreSQL schema.
    pub async fn open(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
        max_conns: usize,
    ) -> StoreResult<Self> {
        let url = url.into();
        let schema = schema.into();
        let namespace = namespace.into();
        validate_pg_schema(&schema)?;
        if namespace.is_empty() || namespace.contains('\0') {
            return Err(StoreError::InvalidInput(
                "namespace must be non-empty".into(),
            ));
        }
        if frame_cap == 0 || max_conns == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap and max_conns must be positive".into(),
            ));
        }
        let mut client = connect_one(&url, &schema).await?;
        let writer_epoch = bootstrap_or_verify_pg(&mut client, &schema, &namespace, true).await?;
        let pool = Arc::new(PoolInner {
            url,
            schema,
            idle: Mutex::new(vec![client]),
            closed: Arc::new(tokio::sync::RwLock::new(false)),
            permits: Arc::new(Semaphore::new(max_conns)),
        });
        Ok(Self {
            pool,
            namespace,
            writer_epoch,
            frame_cap,
            read_only: false,
        })
    }

    pub async fn open_default(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
    ) -> StoreResult<Self> {
        Self::open(
            url,
            schema,
            namespace,
            DEFAULT_CHUNK_BYTES,
            DEFAULT_POOL_SIZE,
        )
        .await
    }

    /// Open an existing PostgreSQL schema strictly read-only.
    pub async fn open_readonly(
        url: impl Into<String>,
        schema: impl Into<String>,
        namespace: impl Into<String>,
        frame_cap: usize,
    ) -> StoreResult<Self> {
        let url = url.into();
        let schema = schema.into();
        let namespace = namespace.into();
        validate_pg_schema(&schema)?;
        if frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame_cap must be positive".into(),
            ));
        }
        let mut client = connect_one(&url, &schema).await?;
        let writer_epoch = bootstrap_or_verify_pg(&mut client, &schema, &namespace, false).await?;
        let pool = Arc::new(PoolInner {
            url,
            schema,
            idle: Mutex::new(vec![client]),
            closed: Arc::new(tokio::sync::RwLock::new(false)),
            permits: Arc::new(Semaphore::new(4)),
        });
        Ok(Self {
            pool,
            namespace,
            writer_epoch,
            frame_cap,
            read_only: true,
        })
    }

    pub(crate) fn frame_cap(&self) -> usize {
        self.frame_cap
    }

    #[cfg(test)]
    pub(crate) fn writer_epoch(&self) -> i64 {
        self.writer_epoch
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub(crate) async fn acquire(&self) -> StoreResult<PooledClient> {
        let acquire = self.pool.permits.clone().acquire_owned();
        #[cfg(test)]
        let acquire = super::load_metrics::pool_permit(acquire);
        let permit = tokio::time::timeout(DEFAULT_ACQUIRE_TIMEOUT, acquire)
            .await
            .map_err(|_| StoreError::ExhaustedBudget("postgres pool exhausted".into()))?
            .map_err(|_| StoreError::Unavailable("postgres pool closed".into()))?;
        let admission = self.pool.closed.clone().read_owned().await;
        if *admission {
            return Err(StoreError::Unavailable("postgres instance drained".into()));
        }
        let existing = {
            let mut g = self.pool.idle.lock().await;
            g.pop().filter(|c| !c.is_closed())
        };
        let client = match existing {
            Some(c) => c,
            None => connect_one(&self.pool.url, &self.pool.schema).await?,
        };
        #[cfg(test)]
        if super::load_metrics::report_config() {
            super::load_metrics::postgres_config(&client, DEFAULT_ACQUIRE_TIMEOUT).await;
        }
        Ok(PooledClient {
            client: Some(client),
            pool: self.pool.clone(),
            _permit: permit,
            _admission: admission,
        })
    }

    pub(crate) fn ensure_writable(&self) -> StoreResult<()> {
        if self.read_only {
            return Err(StoreError::DeniedScope(
                "read-only postgres handle cannot perform writes".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn check_writer_epoch(&self, tx: &Transaction<'_>) -> StoreResult<()> {
        self.ensure_writable()?;
        let current: i64 = tx
            .query_one(
                "SELECT writer_epoch FROM store_meta WHERE singleton = 1 FOR SHARE",
                &[],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        if current != self.writer_epoch {
            return Err(StoreError::Conflict(format!(
                "stale writer_epoch: held {}, active {current}",
                self.writer_epoch
            )));
        }
        Ok(())
    }
}

async fn verify_catalog(client: &Client, schema: &str) -> StoreResult<()> {
    use super::schema::{ACCESS_INDEXES, ColType, PARTIAL_UNIQUE_INDEXES};
    let invalid =
        || StoreError::Unsupported("PostgreSQL catalog differs from storage dictionary".into());
    let columns = client
        .query(
            "SELECT table_name::text, column_name::text, data_type::text,
                is_nullable = 'YES', coalesce(collation_name::text,'')
         FROM information_schema.columns WHERE table_schema = $1",
            &[&schema],
        )
        .await
        .map_err(map_pg_err)?;
    let mut actual = columns
        .into_iter()
        .map(|r| {
            (
                r.get::<_, String>(0),
                r.get::<_, String>(1),
                r.get::<_, String>(2),
                r.get::<_, bool>(3),
                r.get::<_, String>(4),
            )
        })
        .collect::<BTreeSet<_>>();
    for table in TABLES {
        for col in table.columns {
            let (kind, collation) = match col.ty {
                ColType::Text => ("text", "C"),
                ColType::Num | ColType::Millis => ("bigint", ""),
                ColType::Bool => ("boolean", ""),
                _ => ("bytea", ""),
            };
            if !actual.remove(&(
                table.name.into(),
                col.name.into(),
                kind.into(),
                col.nullable,
                collation.into(),
            )) {
                return Err(invalid());
            }
        }
    }
    if !actual.is_empty() {
        return Err(invalid());
    }
    let rows = client
        .query(
            "SELECT t.relname::text, c.contype::text, c.convalidated,
          ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(n,i)
                JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=k.n ORDER BY k.i),
          coalesce(ref.relname::text,''), c.confdeltype::text,
          ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(n,i)
                JOIN pg_attribute a ON a.attrelid=c.confrelid AND a.attnum=k.n ORDER BY k.i),
          pg_get_constraintdef(c.oid)
         FROM pg_constraint c JOIN pg_class t ON t.oid=c.conrelid
         LEFT JOIN pg_class ref ON ref.oid=c.confrelid AND ref.relnamespace=t.relnamespace
         JOIN pg_namespace n ON n.oid=t.relnamespace
         WHERE n.nspname=$1 AND c.contype IN ('p','u','f','c')",
            &[&schema],
        )
        .await
        .map_err(map_pg_err)?;
    let norm_check = |raw: &str| -> String {
        fn tokenize_sql(input: &str) -> Vec<String> {
            let mut out = Vec::new();
            let mut chars = input.chars().peekable();
            while let Some(c) = chars.next() {
                if c.is_whitespace() {
                    continue;
                }
                if c == '\'' {
                    let mut lit = String::from("'");
                    while let Some(ch) = chars.next() {
                        lit.push(ch);
                        if ch == '\'' {
                            if chars.peek() == Some(&'\'') {
                                lit.push(chars.next().unwrap());
                            } else {
                                break;
                            }
                        }
                    }
                    out.push(lit);
                } else if c == ':' && chars.peek() == Some(&':') {
                    // Strip PostgreSQL type cast `::type` (e.g. `::text`, `::character varying`).
                    chars.next();
                    while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
                        chars.next();
                    }
                    let mut ty = String::new();
                    while chars
                        .peek()
                        .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                    {
                        ty.push(chars.next().unwrap().to_ascii_lowercase());
                    }
                    if ty == "character" {
                        let save = chars.clone();
                        while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
                            chars.next();
                        }
                        let mut next = String::new();
                        while chars
                            .peek()
                            .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                        {
                            next.push(chars.next().unwrap().to_ascii_lowercase());
                        }
                        if next != "varying" {
                            chars = save;
                        }
                    }
                } else if c == '"' {
                    let mut ident = String::new();
                    while let Some(ch) = chars.next() {
                        if ch == '"' {
                            if chars.peek() == Some(&'"') {
                                ident.push(chars.next().unwrap());
                            } else {
                                break;
                            }
                        } else {
                            ident.push(ch.to_ascii_lowercase());
                        }
                    }
                    out.push(ident);
                } else if c.is_ascii_alphanumeric() || c == '_' {
                    let mut word = String::from(c.to_ascii_lowercase());
                    while chars
                        .peek()
                        .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                    {
                        word.push(chars.next().unwrap().to_ascii_lowercase());
                    }
                    out.push(word);
                } else if matches!(c, '>' | '<' | '!' | '=') && chars.peek() == Some(&'=') {
                    chars.next();
                    out.push(format!("{c}="));
                } else if c == '<' && chars.peek() == Some(&'>') {
                    chars.next();
                    out.push("<>".into());
                } else {
                    out.push(c.to_string());
                }
            }
            out
        }
        fn strip_redundant_parens(mut tokens: Vec<String>) -> Vec<String> {
            fn match_close(t: &[String], open: usize) -> Option<usize> {
                let mut depth = 0usize;
                for (i, tok) in t.iter().enumerate().skip(open) {
                    if tok == "(" {
                        depth += 1;
                    } else if tok == ")" {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                }
                None
            }
            fn has_top_logical(t: &[String]) -> bool {
                let mut depth = 0usize;
                for tok in t {
                    if tok == "(" {
                        depth += 1;
                    } else if tok == ")" {
                        depth = depth.saturating_sub(1);
                    } else if depth == 0 && (tok == "and" || tok == "or") {
                        return true;
                    }
                }
                false
            }
            fn is_fn_or_in(prev: Option<&str>) -> bool {
                prev.is_some_and(|p| {
                    p == "in"
                        || (p != "and"
                            && p != "or"
                            && p != "not"
                            && p != "("
                            && p != ","
                            && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                })
            }
            let mut changed = true;
            while changed {
                changed = false;
                if tokens.first().map(String::as_str) == Some("(")
                    && match_close(&tokens, 0) == Some(tokens.len() - 1)
                {
                    tokens.remove(tokens.len() - 1);
                    tokens.remove(0);
                    changed = true;
                    continue;
                }
                let mut i = 0;
                while i < tokens.len() {
                    if tokens[i] == "("
                        && let Some(close) = match_close(&tokens, i)
                        && !is_fn_or_in(
                            i.checked_sub(1)
                                .and_then(|k| tokens.get(k))
                                .map(String::as_str),
                        )
                    {
                        let inner = &tokens[i + 1..close];
                        let dup = inner.first().map(String::as_str) == Some("(")
                            && match_close(inner, 0) == Some(inner.len() - 1);
                        if dup || !has_top_logical(inner) {
                            tokens.remove(close);
                            tokens.remove(i);
                            changed = true;
                            break;
                        }
                    }
                    i += 1;
                }
            }
            tokens
        }
        let mut tokens = tokenize_sql(raw);
        if tokens.first().map(String::as_str) == Some("check") {
            tokens.remove(0);
        }
        // Normalize `= any ( array [ ... ] )` -> `in ( ... )` preserving literal casing.
        let mut norm = Vec::with_capacity(tokens.len());
        let mut i = 0;
        while i < tokens.len() {
            if i + 4 < tokens.len()
                && tokens[i] == "="
                && tokens[i + 1] == "any"
                && tokens[i + 2] == "("
                && tokens[i + 3] == "array"
                && tokens[i + 4] == "["
            {
                norm.push("in".into());
                norm.push("(".into());
                i += 5;
                while i < tokens.len() && tokens[i] != "]" {
                    norm.push(tokens[i].clone());
                    i += 1;
                }
                if i < tokens.len() && tokens[i] == "]" {
                    i += 1;
                }
                if i < tokens.len() && tokens[i] == ")" {
                    i += 1;
                }
                norm.push(")".into());
                continue;
            }
            // Normalize `deleted = true` -> `deleted`, `deleted = false` -> `not deleted`.
            if i + 2 < tokens.len()
                && tokens[i] == "deleted"
                && tokens[i + 1] == "="
                && (tokens[i + 2] == "true" || tokens[i + 2] == "false")
            {
                if tokens[i + 2] == "false" {
                    norm.push("not".into());
                }
                norm.push("deleted".into());
                i += 3;
                continue;
            }
            norm.push(tokens[i].clone());
            i += 1;
        }
        strip_redundant_parens(norm).join(" ")
    };
    for table in TABLES {
        let mut actual_checks = std::collections::BTreeMap::<String, usize>::new();
        let mut keys = 0;
        for row in rows.iter().filter(|r| r.get::<_, &str>(0) == table.name) {
            if !row.get::<_, bool>(2) {
                return Err(invalid());
            }
            let cols = row.get::<_, Vec<String>>(3);
            match row.get::<_, &str>(1) {
                "c" => {
                    let def: String = row.get(7);
                    *actual_checks.entry(norm_check(&def)).or_insert(0) += 1;
                }
                "p" if cols == table.pk => keys += 1,
                "u" if table.uniques.iter().any(|u| cols == *u) => keys += 1,
                "f" if table.fks.iter().any(|fk| {
                    cols == fk.cols
                        && row.get::<_, &str>(4) == fk.ref_table
                        && row.get::<_, &str>(5) == (if fk.cascade_delete { "c" } else { "r" })
                        && row.get::<_, Vec<String>>(6) == fk.ref_cols
                }) =>
                {
                    keys += 1
                }
                _ => return Err(invalid()),
            }
        }
        let mut expected_checks = std::collections::BTreeMap::<String, usize>::new();
        for expr in table.pg_checks {
            *expected_checks.entry(norm_check(expr)).or_insert(0) += 1;
        }
        for col in table.columns {
            match col.ty {
                ColType::Hash32 => {
                    *expected_checks
                        .entry(norm_check(&format!("octet_length({}) = 32", col.name)))
                        .or_insert(0) += 1;
                }
                ColType::Num | ColType::Millis => {
                    *expected_checks
                        .entry(norm_check(&format!("{} >= 0", col.name)))
                        .or_insert(0) += 1;
                }
                _ => {}
            }
        }
        if actual_checks != expected_checks {
            return Err(StoreError::Unsupported(format!(
                "PostgreSQL CHECK mismatch on {}: actual={actual_checks:?} expected={expected_checks:?}",
                table.name
            )));
        }
        if keys != 1 + table.uniques.len() + table.fks.len() {
            return Err(invalid());
        }
    }
    let indexes = client
        .query(
            "SELECT ix.relname::text, t.relname::text, i.indisunique, i.indpred IS NOT NULL,
           ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY k(n,j)
                 JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=k.n ORDER BY k.j),
           coalesce(pg_get_expr(i.indpred, i.indrelid), '')
         FROM pg_index i JOIN pg_class t ON t.oid=i.indrelid JOIN pg_class ix ON ix.oid=i.indexrelid
         JOIN pg_namespace n ON n.oid=t.relnamespace WHERE n.nspname=$1 AND i.indisvalid",
            &[&schema],
        )
        .await
        .map_err(map_pg_err)?;
    let norm = |s: &str| {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '(' && *c != ')')
            .collect::<String>()
            .to_ascii_lowercase()
    };
    for (name, table, cols, partial, expected_pred) in ACCESS_INDEXES
        .iter()
        .map(|i| (i.name, i.table, i.cols, false, ""))
        .chain(
            PARTIAL_UNIQUE_INDEXES
                .iter()
                .map(|i| (i.name, i.table, i.cols, true, i.pg_where)),
        )
    {
        if !indexes.iter().any(|r| {
            r.get::<_, &str>(0) == name
                && r.get::<_, &str>(1) == table
                && r.get::<_, bool>(2) == partial
                && r.get::<_, bool>(3) == partial
                && r.get::<_, Vec<String>>(4) == cols
                && (!partial || norm(r.get::<_, &str>(5)) == norm(expected_pred))
        }) {
            return Err(invalid());
        }
    }
    Ok(())
}

async fn bootstrap_or_verify_pg(
    client: &mut Client,
    schema: &str,
    expected_namespace: &str,
    allow_bootstrap: bool,
) -> StoreResult<i64> {
    let rows = client
        .query(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = $1 AND table_type = 'BASE TABLE'",
            &[&schema],
        )
        .await
        .map_err(map_pg_err)?;
    let existing: BTreeSet<String> = rows.into_iter().map(|r| r.get::<_, String>(0)).collect();

    if existing.is_empty() {
        if !allow_bootstrap {
            return Err(StoreError::Unsupported(
                "empty postgres schema cannot be opened read-only".into(),
            ));
        }
        let ddl = render_ddl(Engine::Postgres);
        let tx = client.transaction().await.map_err(map_pg_err)?;
        tx.batch_execute(&ddl).await.map_err(map_pg_err)?;
        tx.execute(
            "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since) VALUES (1, $1, $2, 1, NULL)",
            &[&expected_namespace, &SCHEMA_FORMAT_VERSION],
        )
        .await
        .map_err(map_pg_err)?;
        commit_write_pg(tx).await?;
        return Ok(1);
    }

    let expected_tables: BTreeSet<String> = TABLES.iter().map(|t| t.name.to_owned()).collect();
    if existing != expected_tables {
        return Err(StoreError::Unsupported(
            "incompatible or mixed postgres schema; refusing before any write".into(),
        ));
    }

    // Check store_meta.format BEFORE full catalog verification so legacy v2 schemas fail closed
    // with an actionable upgrade/reset message.
    if let Ok(Some(meta)) = client
        .query_opt("SELECT format FROM store_meta WHERE singleton = 1", &[])
        .await
        && let Ok(format) = meta.try_get::<_, i64>(0)
        && format != SCHEMA_FORMAT_VERSION
    {
        return Err(StoreError::Unsupported(format!(
            "unsupported postgres store format {format}; expected {SCHEMA_FORMAT_VERSION} (archive or reset the v{format} schema before starting microcrab-server)"
        )));
    }

    verify_catalog(client, schema).await?;
    let row = client
        .query_opt(
            "SELECT namespace, format, writer_epoch FROM store_meta WHERE singleton = 1",
            &[],
        )
        .await
        .map_err(map_pg_err)?;
    let Some(meta) = row else {
        return Err(StoreError::Corrupt(
            "store_meta singleton row missing in postgres schema".into(),
        ));
    };
    let ns: String = meta.get(0);
    let format: i64 = meta.get(1);
    let epoch: i64 = meta.get(2);
    if format != SCHEMA_FORMAT_VERSION {
        return Err(StoreError::Unsupported(format!(
            "unsupported postgres store format {format}; expected {SCHEMA_FORMAT_VERSION} (archive or reset the v{format} schema before starting microcrab-server)"
        )));
    }
    if ns != expected_namespace {
        return Err(StoreError::DeniedScope(
            "postgres store namespace does not match".into(),
        ));
    }
    if allow_bootstrap {
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let next_epoch: i64 = tx
            .query_one(
                "UPDATE store_meta SET writer_epoch = writer_epoch + 1 WHERE singleton = 1 RETURNING writer_epoch",
                &[],
            )
            .await
            .map_err(map_pg_err)?
            .get(0);
        commit_write_pg(tx).await?;
        Ok(next_epoch)
    } else {
        Ok(epoch)
    }
}

/// After sending COMMIT, a lost response cannot prove a rollback. Leave
/// reconciliation to the caller holding the original operation identity.
/// Ordinary statements, explicit rollback and read snapshots use map_pg_err.
async fn commit_write_pg(tx: Transaction<'_>) -> StoreResult<()> {
    tx.commit().await.map_err(|err| match err.code() {
        None => StoreError::Unknown(format!("postgres commit acknowledgement lost: {err}")),
        Some(code)
            if *code == SqlState::TRANSACTION_RESOLUTION_UNKNOWN
                || *code == SqlState::T_R_STATEMENT_COMPLETION_UNKNOWN
                || *code == SqlState::CONNECTION_FAILURE =>
        {
            StoreError::Unknown(format!("postgres commit outcome unknown ({})", code.code()))
        }
        Some(_) => map_pg_err(err),
    })
}

pub(crate) fn map_pg_err(err: tokio_postgres::Error) -> StoreError {
    if let Some(code) = err.code() {
        if *code == SqlState::UNIQUE_VIOLATION
            || *code == SqlState::FOREIGN_KEY_VIOLATION
            || *code == SqlState::CHECK_VIOLATION
            || *code == SqlState::T_R_SERIALIZATION_FAILURE
            || *code == SqlState::T_R_DEADLOCK_DETECTED
        {
            return StoreError::Conflict(err.to_string());
        }
    }
    StoreError::Unavailable(err.to_string())
}

pub(crate) async fn ensure_owner_pg(
    tx: &Transaction<'_>,
    owner: &str,
    writes: &mut WriteCounts,
) -> StoreResult<()> {
    let n = tx
        .execute(
            "INSERT INTO owners(owner, rev, library_bytes) VALUES ($1, 0, 0) ON CONFLICT (owner) DO NOTHING",
            &[&owner],
        )
        .await
        .map_err(map_pg_err)?;
    writes.rows_inserted += n;
    Ok(())
}

pub(crate) async fn require_live_session_pg(
    tx: &Transaction<'_>,
    owner: &str,
    session_id: &str,
    allow_creating: bool,
) -> StoreResult<SessionStateKind> {
    let row = tx
        .query_opt(
            "SELECT owner, state FROM sessions WHERE sid = $1 FOR SHARE",
            &[&session_id],
        )
        .await
        .map_err(map_pg_err)?;
    crate::storage::sql::rows::require_live_session_row(
        row.map(|r| (r.get(0), r.get(1))),
        owner,
        session_id,
        allow_creating,
    )
}

pub(crate) async fn read_content_pg(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    digest: Digest32,
    frame_cap: usize,
) -> StoreResult<Option<Vec<u8>>> {
    use futures_util::TryStreamExt;
    use tokio_postgres::types::ToSql;

    let d_slice: &[u8] = digest.as_bytes();
    let cap =
        i64::try_from(frame_cap.saturating_add(MAX_ENCODED_FRAME_OVERHEAD)).unwrap_or(i64::MAX);
    let params: [&(dyn ToSql + Sync); 4] = [&domain.owner(), &domain.scope_key(), &d_slice, &cap];
    // Keep manifest and chunks in one statement snapshot. Suppress oversized
    // bytea values on the server before the driver can buffer them.
    let rows = tx
        .query_raw(
            "SELECT c.length, c.chunk_count, \
                    CASE WHEN x.ordinal IS NULL AND octet_length(c.inline_bytes) <= $4::bigint \
                         THEN c.inline_bytes END, \
                    x.ordinal, CASE WHEN c.inline_bytes IS NULL AND octet_length(x.chunk) <= $4::bigint \
                         THEN x.chunk END \
             FROM contents c LEFT JOIN content_chunks x USING (owner, scope, digest) \
             WHERE c.owner = $1 AND c.scope = $2 AND c.digest = $3 ORDER BY x.ordinal",
            params,
        )
        .await
        .map_err(map_pg_err)?;
    let mut rows = std::pin::pin!(rows);
    let mut assembly = None;
    while let Some(row) = rows.try_next().await.map_err(map_pg_err)? {
        if assembly.is_none() {
            assembly = Some(ContentAssembly::new(
                row.get(0),
                row.get(1),
                row.get(2),
                frame_cap,
            )?);
        }
        if let (Some(value), Some(ordinal)) = (&mut assembly, row.get(3)) {
            value.push(ordinal, row.get(4))?;
        }
    }
    assembly
        .map(|value| value.finish(digest.as_bytes()))
        .transpose()
}

pub(crate) async fn put_content_pg(
    tx: &Transaction<'_>,
    domain: &ContentDomain,
    bytes: &[u8],
    frame_cap: usize,
    writes: &mut WriteCounts,
) -> StoreResult<ContentRef> {
    domain.validate()?;
    ensure_owner_pg(tx, domain.owner(), writes).await?;
    let prepared = prepare_content(bytes, frame_cap).map_err(StoreError::InvalidInput)?;
    let d = Digest32(prepared.digest);
    if let Some(existing) = read_content_pg(tx, domain, d, frame_cap).await? {
        if existing != bytes {
            return Err(StoreError::Corrupt(
                "content digest collision or corrupt manifest in scope".into(),
            ));
        }
        writes.content_reused_hits += 1;
        return Ok(ContentRef {
            domain: domain.clone(),
            digest: d,
            length: prepared.length as u64,
        });
    }
    let owner = domain.owner();
    let scope = domain.scope_key();
    let d_slice: &[u8] = &prepared.digest;
    let chunk_count = prepared.chunks.len() as i64;
    let inline_param: Option<&[u8]> = prepared.inline_bytes.as_deref();
    let inserted = tx
        .execute(
            "INSERT INTO contents(owner, scope, digest, length, inline_bytes, chunk_count) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (owner, scope, digest) DO NOTHING",
            &[&owner, &scope, &d_slice, &prepared.length, &inline_param, &chunk_count],
        )
        .await
        .map_err(map_pg_err)?;
    if inserted == 0 {
        let existing = read_content_pg(tx, domain, d, frame_cap)
            .await?
            .ok_or_else(|| StoreError::Corrupt("concurrent manifest vanished".into()))?;
        if existing != bytes {
            return Err(StoreError::Corrupt(
                "digest collision on concurrent insert".into(),
            ));
        }
        writes.content_reused_hits += 1;
        return Ok(ContentRef {
            domain: domain.clone(),
            digest: d,
            length: prepared.length as u64,
        });
    }
    for (idx, chunk) in prepared.chunks.iter().enumerate() {
        let ord = idx as i64;
        let chunk_slice: &[u8] = chunk.as_slice();
        tx.execute(
            "INSERT INTO content_chunks(owner, scope, digest, ordinal, chunk) VALUES ($1, $2, $3, $4, $5)",
            &[&owner, &scope, &d_slice, &ord, &chunk_slice],
        )
        .await
        .map_err(map_pg_err)?;
    }
    writes.rows_inserted += 1 + prepared.chunks.len() as u64;
    writes.content_manifests_added += 1;
    writes.content_chunks_added += prepared.chunks.len() as u64;
    writes.content_bytes_added += bytes.len() as u64;
    Ok(ContentRef {
        domain: domain.clone(),
        digest: d,
        length: prepared.length as u64,
    })
}

#[async_trait]
impl InstanceAuthority for PostgresStorageInstance {
    async fn meta(&self) -> StoreResult<StoreMeta> {
        let client = self.acquire().await?;
        let r = client
            .query_one(
                "SELECT namespace, format, writer_epoch, dashboard_since FROM store_meta WHERE singleton = 1",
                &[],
            )
            .await
            .map_err(map_pg_err)?;
        let ns: String = r.get(0);
        if ns != self.namespace {
            return Err(StoreError::DeniedScope("namespace mismatch".into()));
        }
        Ok(StoreMeta {
            namespace: ns,
            format: r.get::<_, i64>(1) as u64,
            writer_epoch: r.get::<_, i64>(2) as u64,
            dashboard_since_ms: r.get::<_, Option<i64>>(3).map(|v| v as u64),
            durable: true,
        })
    }

    async fn is_durable(&self) -> bool {
        true
    }

    async fn drain(&self) -> StoreResult<()> {
        let mut closed = self.pool.closed.write().await;
        *closed = true;
        self.pool.permits.close();
        self.pool.idle.lock().await.clear();
        Ok(())
    }

    async fn get_session_scope(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<(SessionScope, SessionStateKind)>> {
        let client = self.acquire().await?;
        let row = client
            .query_opt(
                crate::storage::sql::queries::SELECT_RUNTIME_SCOPE,
                &[&owner.owner, &session_id],
            )
            .await
            .map_err(map_pg_err)?;
        row.map(|r| {
            let scope = SessionScope {
                owner: owner.owner.clone(),
                session_id: session_id.to_owned(),
                root_session: r.get(0),
                parent_session: r.get(1),
                project_id: r.get(2),
            };
            Ok((scope, parse_session_state(r.get(3))?))
        })
        .transpose()
    }

    async fn list_session_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionScope>> {
        Ok(DirectoryPort::list_descendants(self, owner, root_session)
            .await?
            .into_iter()
            .map(|d| d.scope)
            .collect())
    }
}

#[async_trait]
impl ContentPort for PostgresStorageInstance {
    async fn put_bytes(
        &self,
        domain: &ContentDomain,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<ContentRef>> {
        self.ensure_writable()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        self.check_writer_epoch(&tx).await?;
        if let ContentDomain::Session { owner, session_id } = domain {
            let _ = require_live_session_pg(&tx, owner, session_id, true).await?;
        }
        let mut writes = WriteCounts::zero();
        let cref = put_content_pg(&tx, domain, bytes, self.frame_cap, &mut writes).await?;
        commit_write_pg(tx).await?;
        Ok(CommitOutcome {
            replayed: writes.content_manifests_added == 0,
            value: cref,
            writes,
        })
    }

    async fn get_bytes(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<Vec<u8>>> {
        domain.validate()?;
        let mut client = self.acquire().await?;
        let tx = client.transaction().await.map_err(map_pg_err)?;
        let out = read_content_pg(&tx, domain, digest, self.frame_cap).await?;
        tx.commit().await.map_err(map_pg_err)?;
        Ok(out)
    }

    async fn chunk_count(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<u64>> {
        domain.validate()?;
        let client = self.acquire().await?;
        let d_slice: &[u8] = digest.as_bytes();
        let row = client
            .query_opt(
                "SELECT length, chunk_count FROM contents WHERE owner = $1 AND scope = $2 AND digest = $3",
                &[&domain.owner(), &domain.scope_key(), &d_slice],
            )
            .await
            .map_err(map_pg_err)?;
        row.map(|r| checked_chunk_count(r.get(0), r.get(1), self.frame_cap))
            .transpose()
    }
}
