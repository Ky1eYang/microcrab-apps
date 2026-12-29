//! Content fixtures run against each isolated P3/P4 instance.

use super::{AppStorage, CAP, ContentDomain, Digest32, StoreError};

fn domain(case: &str) -> ContentDomain {
    ContentDomain::OwnerLibrary {
        owner: format!("frames-{case}"),
    }
}

pub(in crate::storage::tests) async fn boundaries(store: &AppStorage, label: &str) {
    let db = store.backend();
    let scope = domain("boundaries");
    for (len, chunks) in [
        (0, 0),
        (CAP - 1, 0),
        (CAP, 0),
        (CAP + 1, 2),
        (2 * CAP, 2),
        (3 * CAP + 19, 4),
    ] {
        let body: Vec<_> = (0..len).map(|i| (i % 251) as u8).collect();
        let digest = Digest32::of_bytes(&body);
        assert!(db.get_bytes(&scope, digest).await.unwrap().is_none());
        assert_eq!(db.chunk_count(&scope, digest).await.unwrap(), None);
        let first = db.put_bytes(&scope, &body).await.unwrap();
        assert!(!first.replayed);
        assert_eq!(first.value.digest, digest);
        assert_eq!(first.value.length, len as u64);
        assert_eq!(first.writes.content_manifests_added, 1);
        assert_eq!(first.writes.content_bytes_added, len as u64);
        assert_eq!(first.writes.content_chunks_added, chunks);
        assert_eq!(db.chunk_count(&scope, digest).await.unwrap(), Some(chunks));
        let bytes = db.get_bytes(&scope, digest).await.unwrap().unwrap();
        assert!(bytes == body, "{label} failed to reconstruct {len} bytes");
        let replay = db.put_bytes(&scope, &body).await.unwrap();
        assert!(replay.replayed && replay.writes.is_zero_business_write());
        assert_eq!(replay.value, first.value);
    }
    eprintln!(
        "[S5] backend={label} F={CAP} lengths=0,F-1,F,F+1,2F,3F+19 chunks=0,0,0,2,2,4 replay_writes=0"
    );
}

async fn reject_corruption(store: &AppStorage, case: &str, body: &[u8]) {
    let scope = domain(case);
    let digest = Digest32::of_bytes(body);
    let db = store.backend();
    assert!(
        matches!(
            db.get_bytes(&scope, digest).await,
            Err(StoreError::Corrupt(_))
        ),
        "{case} must be detected on read"
    );
    assert!(
        matches!(
            db.put_bytes(&scope, body).await,
            Err(StoreError::Corrupt(_))
        ),
        "{case} must be detected before content reuse"
    );
}

#[cfg(feature = "storage-file")]
pub(in crate::storage::tests) async fn corrupt_file(store: &AppStorage, root: &std::path::Path) {
    let body = vec![0; CAP + 17];
    for (case, bad) in [
        ("changed", vec![1; CAP + 17]),
        ("extended", vec![0; 4 * CAP]),
    ] {
        let scope = domain(case);
        let value = store
            .backend()
            .put_bytes(&scope, &body)
            .await
            .unwrap()
            .value;
        let path = root
            .join("contents")
            .join(Digest32::of_bytes(scope.owner().as_bytes()).to_hex())
            .join(Digest32::of_bytes(scope.scope_key().as_bytes()).to_hex())
            .join(value.digest.to_hex());
        assert!(path.is_file());
        std::fs::write(path, bad).unwrap();
        reject_corruption(store, case, &body).await;
    }
}

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
const CASES: &[&str] = &[
    "extra-inline-chunk",
    "oversized-inline",
    "short-first",
    "oversized-first",
    "missing-tail",
    "skipped-ordinal",
    "wrong-digest",
    "huge-length",
    "huge-count",
    "zip-bomb",
];

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
fn original(case: &str) -> Vec<u8> {
    match case {
        "extra-inline-chunk" => Vec::new(),
        "wrong-digest" => vec![1; CAP + 17],
        "zip-bomb" => vec![b'z'; 2048],
        _ => vec![0; CAP + 17],
    }
}

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
fn zip_bomb_hex() -> String {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::io::Write;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(&vec![b'z'; 64 * 1024]).unwrap();
    let deflated = enc.finish().unwrap();
    let mut frame = Vec::with_capacity(5 + deflated.len());
    frame.push(0x01);
    frame.extend_from_slice(&2048u32.to_le_bytes());
    frame.extend_from_slice(&deflated);
    let mut hex = String::with_capacity(frame.len() * 2);
    for b in frame {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Deliberately damage only synthetic objects in the matrix's private store.
/// Both alternate splits preserve every byte and digest of the original value.
#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
async fn inject_sql(store: &AppStorage, prefix: &str, zeros: fn(usize) -> String) -> String {
    for &case in CASES {
        store
            .backend()
            .put_bytes(&domain(case), &original(case))
            .await
            .unwrap();
    }
    let contents = format!("{prefix}contents");
    let chunks = format!("{prefix}content_chunks");
    let huge = i64::MAX;
    let huge_count = (huge as u64).div_ceil(CAP as u64);
    let body = zeros(CAP + 17);
    let mut sql = format!(
        "INSERT INTO {chunks}(owner, scope, digest, ordinal, chunk)
             SELECT owner, scope, digest, 0, {one} FROM {contents} WHERE owner='frames-extra-inline-chunk';
         DELETE FROM {chunks} WHERE owner='frames-oversized-inline';
         UPDATE {contents} SET inline_bytes={body}, chunk_count=0 WHERE owner='frames-oversized-inline';
         DELETE FROM {chunks} WHERE owner='frames-missing-tail' AND ordinal=1;
         UPDATE {chunks} SET ordinal=2 WHERE owner='frames-skipped-ordinal' AND ordinal=1;
         UPDATE {chunks} SET chunk={tail} WHERE owner='frames-wrong-digest' AND ordinal=1;
         UPDATE {contents} SET length={huge} WHERE owner='frames-huge-length';
         UPDATE {contents} SET length={huge}, chunk_count={huge_count} WHERE owner='frames-huge-count';
         UPDATE {contents} SET inline_bytes={bomb} WHERE owner='frames-zip-bomb';",
        one = zeros(2),
        tail = zeros(18),
        bomb = if prefix.is_empty() {
            format!("X'{}'", zip_bomb_hex())
        } else {
            format!("decode('{}', 'hex')", zip_bomb_hex())
        },
    );
    for (case, width) in [("short-first", CAP - 1), ("oversized-first", CAP + 2)] {
        let first = zeros(width);
        let last = zeros(CAP + 17 - width + 1);
        sql.push_str(&format!(
            "UPDATE {chunks} SET chunk=CASE WHEN ordinal=0 THEN {first} ELSE {last} END
             WHERE owner='frames-{case}';"
        ));
    }
    sql
}

#[cfg(feature = "storage-sqlite")]
pub(in crate::storage::tests) async fn corrupt_sqlite(store: &AppStorage, path: &std::path::Path) {
    let sql = inject_sql(store, "", |n| format!("zeroblob({n})")).await;
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
    for &case in CASES {
        reject_corruption(store, case, &original(case)).await;
    }
}

#[cfg(feature = "storage-postgres")]
pub(in crate::storage::tests) async fn corrupt_postgres(
    store: &AppStorage,
    admin: &tokio_postgres::Client,
    schema: &str,
) {
    let sql = inject_sql(store, &format!("\"{schema}\"."), |n| {
        format!("decode(repeat('00', {n}), 'hex')")
    })
    .await;
    admin.batch_execute(&sql).await.unwrap();
    for &case in CASES {
        reject_corruption(store, case, &original(case)).await;
    }
}
