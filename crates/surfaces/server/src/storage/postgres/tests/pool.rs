//! Cut only this fixture's own client socket. The server and other sessions
//! receive no cancellation, termination, or configuration commands.
use super::*;
use crate::storage::domain::operations::OperationPhase;
use crate::storage::domain::ports::{OwnerStorePort, ServerExtensionPort};
use crate::storage::orchestrator::receipts::OwnerMutation;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::config::Host;

const OWNER: &str = "pool-owner";
const OP: &str = "pool-cas";
const NS: &str = "pool-disconnect";

#[derive(Clone, Copy, PartialEq)]
enum Cut {
    BeforeCommit,
    AfterCommit,
}

struct TestSocket<S> {
    socket: S,
    cut: Cut,
    fired: Arc<AtomicBool>,
    awaiting_ack: bool,
    ack_prefix: usize,
}

impl<S> TestSocket<S> {
    fn disconnect(&self) -> io::Error {
        self.fired.store(true, Ordering::Release);
        io::Error::from(io::ErrorKind::ConnectionAborted)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for TestSocket<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // tokio-postgres sends the top-level COMMIT as a simple Query.
        // The preceding statements have already completed on this socket.
        if buf.ends_with(b"Q\0\0\0\x0bCOMMIT\0") {
            if self.cut == Cut::BeforeCommit {
                return Poll::Ready(Err(self.disconnect()));
            }
            self.awaiting_ack = true;
        }
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for TestSocket<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let start = buf.filled().len();
        ready!(Pin::new(&mut self.socket).poll_read(cx, buf))?;
        if self.awaiting_ack {
            // Withhold the complete CommandComplete from the driver, even
            // when its bytes arrived across multiple reads.
            const ACK: &[u8] = b"C\0\0\0\x0bCOMMIT\0";
            for index in start..buf.filled().len() {
                let byte = buf.filled()[index];
                if byte == ACK[self.ack_prefix] {
                    self.ack_prefix += 1;
                } else {
                    self.ack_prefix = (byte == ACK[0]) as usize;
                }
                if self.ack_prefix == ACK.len() {
                    self.awaiting_ack = false;
                    buf.set_filled(start);
                    return Poll::Ready(Err(self.disconnect()));
                }
            }
        }
        Poll::Ready(Ok(()))
    }
}

async fn install_socket<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    pg: &PostgresStorageInstance,
    cfg: &tokio_postgres::Config,
    cut: Cut,
    socket: S,
) -> tokio::task::JoinHandle<()> {
    let fired = Arc::new(AtomicBool::new(false));
    let io = TestSocket {
        socket,
        cut,
        fired: fired.clone(),
        awaiting_ack: false,
        ack_prefix: 0,
    };
    let (client, connection) = cfg.connect_raw(io, NoTls).await.unwrap();
    let driver = tokio::spawn(async move {
        assert!(connection.await.is_err());
        assert!(
            fired.load(Ordering::Acquire),
            "unexpected connection failure"
        );
    });
    client
        .batch_execute(&format!("SET search_path TO \"{}\"", pg.pool.schema))
        .await
        .unwrap();
    let mut slot = pg.pool.idle.lock().await;
    assert_eq!(slot.len(), 1);
    slot[0] = client;
    driver
}

async fn disconnect_on(pg: &PostgresStorageInstance, cut: Cut) -> tokio::task::JoinHandle<()> {
    let cfg: tokio_postgres::Config = pg.pool.url.parse().unwrap();
    let port = cfg.get_ports().first().copied().unwrap_or(5432);
    let socket = if let Some(addr) = cfg.get_hostaddrs().first() {
        tokio::net::TcpStream::connect((*addr, port)).await
    } else {
        match cfg.get_hosts().first().expect("explicit test host") {
            Host::Tcp(host) => tokio::net::TcpStream::connect((host.as_str(), port)).await,
            #[cfg(unix)]
            Host::Unix(path) => {
                let socket = tokio::net::UnixStream::connect(path.join(format!(".s.PGSQL.{port}")))
                    .await
                    .unwrap();
                return install_socket(pg, &cfg, cut, socket).await;
            }
        }
    }
    .unwrap();
    install_socket(pg, &cfg, cut, socket).await
}

fn change(bytes: &[u8]) -> OwnerMutation {
    OwnerMutation::ConfigurationCas {
        kind: "provider".into(),
        target: "one".into(),
        expected_rev: 0,
        deleted: false,
        value_bytes: Some(bytes.to_vec()),
    }
}

async fn exercise(url: String, schema: String) {
    let owner = OwnerScope::new(OWNER).unwrap();
    let mutation = change(b"original");
    let binding = mutation.canonical_binding(OP, OWNER).unwrap();
    let pg = PostgresStorageInstance::open(&url, &schema, NS, 64, 1)
        .await
        .unwrap();

    // Occupy the sole permit through the real acquisition deadline. No
    // injection, alternate timeout, fallback connection or extra write.
    let mut held = pg.acquire().await.unwrap();
    let started = tokio::time::Instant::now();
    let blocked = tokio::time::timeout(
        DEFAULT_ACQUIRE_TIMEOUT + Duration::from_secs(3),
        pg.execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 10),
    )
    .await
    .expect("bounded pool admission");
    assert!(matches!(blocked, Err(StoreError::ExhaustedBudget(_))));
    assert!(started.elapsed() >= DEFAULT_ACQUIRE_TIMEOUT);

    // A real rejection at COMMIT is a confirmed abort. The temporary
    // constraint belongs solely to this connection and rolls back with it.
    let tx = held.transaction().await.unwrap();
    tx.batch_execute(
        "CREATE TEMP TABLE reject_at_commit (n int UNIQUE DEFERRABLE INITIALLY DEFERRED)
         ON COMMIT DROP; INSERT INTO reject_at_commit VALUES (1), (1)",
    )
    .await
    .unwrap();
    assert!(matches!(
        commit_write_pg(tx).await,
        Err(StoreError::Conflict(_))
    ));
    drop(held);
    assert!(pg.get_operation(&owner, OP).await.unwrap().is_none());
    assert!(
        pg.get_configuration(&owner, "provider", "one")
            .await
            .unwrap()
            .is_none()
    );

    // Both cuts are indistinguishable at the client's COMMIT boundary.
    // Re-enter through the pool and observe before retrying the same identity.
    for cut in [Cut::BeforeCommit, Cut::AfterCommit] {
        let driver = disconnect_on(&pg, cut).await;
        let result = pg
            .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 20)
            .await;
        assert!(matches!(result, Err(StoreError::Unknown(_))));
        driver.await.unwrap();
        let op = pg.get_operation(&owner, OP).await.unwrap();
        let value = pg
            .get_configuration(&owner, "provider", "one")
            .await
            .unwrap();
        if cut == Cut::BeforeCommit {
            assert!(op.is_none() && value.is_none());
        } else {
            assert_eq!(op.unwrap().binding, binding);
            assert_eq!(value.unwrap().rev, 1);
        }
    }

    let epoch = pg.writer_epoch();
    pg.drain().await.unwrap();
    assert!(matches!(pg.meta().await, Err(StoreError::Unavailable(_))));
    drop(pg);
    let cold = PostgresStorageInstance::open(&url, &schema, NS, 64, 1)
        .await
        .unwrap();
    assert_eq!(cold.writer_epoch(), epoch + 1);
    let op = cold.get_operation(&owner, OP).await.unwrap().unwrap();
    assert_eq!(op.binding, binding);
    assert_eq!(op.phase, OperationPhase::Succeeded);
    assert_eq!(op.created_ms, 20);
    let original = cold
        .get_configuration(&owner, "provider", "one")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(original.rev, 1);
    assert_eq!(
        original.value_bytes.as_deref(),
        Some(b"original".as_slice())
    );
    let replay = cold
        .execute_owner_mutation_with_op(binding, mutation, 30)
        .await
        .unwrap();
    assert!(replay.replayed && replay.writes.is_zero_business_write());
    assert_eq!(replay.value.committed_rev, 1);
    assert_eq!(Some(replay.value), op.owner_receipt);
    let other = change(b"changed");
    let mismatch = other.canonical_binding(OP, OWNER).unwrap();
    assert!(matches!(
        cold.execute_owner_mutation_with_op(mismatch, other, 40)
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(cold.get_operation(&owner, OP).await.unwrap().unwrap(), op);
    assert_eq!(
        cold.get_configuration(&owner, "provider", "one")
            .await
            .unwrap(),
        Some(original)
    );
    cold.drain().await.unwrap();
}

#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn postgres_pool_deadline_disconnects_and_cold_replay() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").expect("live PostgreSQL test URL");
    let schema = TempSchema::create(&url)
        .await
        .expect("isolated PostgreSQL test schema");
    let result = tokio::spawn(exercise(url, schema.name.clone())).await;
    schema.drop_schema().await;
    result.unwrap();
}
