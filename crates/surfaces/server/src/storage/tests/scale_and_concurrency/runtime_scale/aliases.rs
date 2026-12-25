//! Fixed-fan-out version changes. Only the initial seed and cold replay need
//! all entry bodies. Snapshot validation and observer reads are outside timing.
use super::{AppStorage, Digest32, Fixture, Journal, OwnerScope, Q, WriteProbe, create, signature};
use crate::storage::tests::idempotency_and_owners::round4_review::open;
use microcrab_session::runtime::journal::{
    FileVersions,
    file_versions_types::{Authority, Entry, FileVersionHeader},
};
use microcrab_storage::ir::ContentDomain;
use std::{
    collections::BTreeMap,
    time::{Instant, SystemTime},
};

// Make the observed key a collision alias. Its embedded NUL must survive the
// JSON key encoding on the wire and PostgreSQL's text column.
const TARGET: &str = "fv_0000000000000000:src/00000.txt\0\x31";

fn versions(sid: &str, n: usize, observed: bool) -> FileVersions {
    let header = FileVersionHeader {
        session: sid.into(),
        revision: if observed { 2 } else { 1 },
        generation: 1,
        salt: uuid::Uuid::from_u128(42),
        authority: Some(Authority {
            host: "local".into(),
            epoch: 1,
        }),
    };
    let entries = (0..n)
        .map(|i| {
            let key = if i == 0 {
                TARGET.into()
            } else {
                format!("fv_{i:016x}")
            };
            let entry = Entry {
                generation: 1,
                path: format!("src/{i:05}.txt"),
                version: format!("{i:016x}").repeat(4),
                observed: i != 0 || observed,
            };
            (key, entry)
        })
        .collect();
    FileVersions::from_parts(header, entries)
}

async fn check_rows(s: &AppStorage, label: &str, sid: &str, expected: &FileVersions) {
    let rows = s
        .backend()
        .read_recovery(&OwnerScope::new("owner").unwrap(), sid, true)
        .await
        .unwrap()
        .unwrap();
    let header = expected.header();
    let state = rows.state;
    assert_eq!(state.owner, "owner", "{label} {sid}");
    assert_eq!(state.session_id, sid, "{label} {sid}");
    assert_eq!(state.version_rev, header.revision, "{label} {sid}");
    assert_eq!(state.generation, header.generation, "{label} {sid}");
    assert_eq!(state.salt, header.salt.to_string(), "{label} {sid}");
    assert_eq!(
        state.authority_bytes,
        Some(serde_json::to_vec(&header.authority.unwrap()).unwrap())
    );
    assert_eq!(
        (state.rev, state.ledger),
        (0, Digest32::of_bytes(&[])),
        "{label} {sid}"
    );
    assert_eq!(
        rows.versions.len(),
        expected.entries().len(),
        "{label} {sid}"
    );
    let mut rows: BTreeMap<_, _> = rows.versions.into_iter().collect();
    for (alias, entry) in expected.entries() {
        let encoded = serde_json::to_string(alias).unwrap();
        assert_eq!(
            rows.remove(&encoded),
            Some(signature(entry)),
            "{label} {sid} alias {encoded}"
        );
    }
    assert!(rows.is_empty(), "{label} {sid} unexpected aliases");
}

// File objects sit outside the WAL. Check their metadata in this session only;
// cold replay independently verifies and decodes every referenced object.
fn objects(_fixture: &Fixture, _sid: &str) -> Option<BTreeMap<String, (u64, SystemTime)>> {
    #[cfg(feature = "storage-file")]
    if let Fixture::File(root) = _fixture {
        let scope = root
            .join("contents")
            .join(Digest32::of_bytes(b"owner").to_hex())
            .join(Digest32::of_bytes(_sid.as_bytes()).to_hex());
        let files = std::fs::read_dir(scope)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                assert!(meta.is_file());
                (
                    entry.file_name().into_string().unwrap(),
                    (meta.len(), meta.modified().unwrap()),
                )
            })
            .collect();
        return Some(files);
    }
    None
}

pub(super) async fn update(s: &AppStorage, label: &str, probe: &WriteProbe, fixture: &Fixture) {
    for n in Q {
        let sid = format!("runtime-alias-{n:05}");
        let journal = create(s, &sid).await;
        assert!(journal.supports_file_versions());
        let prior = versions(&sid, n, false);
        journal
            .commit_file_versions(&sid, prior.clone())
            .await
            .unwrap();
        check_rows(s, label, &sid, &prior).await;
        let next = versions(&sid, n, true);
        let observed = &next.entries()[TARGET];
        let delta = next
            .check_incremental_successor(&sid, &prior)
            .unwrap()
            .unwrap();
        assert_eq!(
            delta,
            [(TARGET.to_owned(), observed.clone())],
            "{label} Q={n}"
        );
        let body = serde_json::to_vec(observed).unwrap();
        let key_bytes = serde_json::to_vec(TARGET).unwrap().len();
        let digest = Digest32::of_bytes(&body);
        let before = objects(fixture, &sid);
        // Exclude the bulk seed, the preceding Session close and all diagnostics.
        let _ = probe.take_counts().await;
        let started = Instant::now();
        journal
            .commit_file_versions(&sid, next.clone())
            .await
            .unwrap();
        let elapsed = started.elapsed().as_micros();
        let changes = probe.take_counts().await;
        let op = if before.is_some() { "UPSERT" } else { "UPDATE" };
        let mut expected = BTreeMap::from([
            (("file_versions".to_string(), op.to_string()), 1),
            (("mutation_state".to_string(), op.to_string()), 1),
        ]);
        if let Some(before) = before {
            assert!(!before.contains_key(&digest.to_hex()));
            let mut after = objects(fixture, &sid).unwrap();
            assert_eq!(after.remove(&digest.to_hex()).unwrap().0, body.len() as u64);
            assert!(after == before, "{label} Q={n} additional object changes");
        } else {
            expected.insert(("contents".to_string(), "INSERT".to_string()), 1);
        }
        assert_eq!(changes, expected, "{label} Q={n} update");
        let domain = ContentDomain::Session {
            owner: "owner".into(),
            session_id: sid.clone(),
        };
        let bytes = s
            .backend()
            .get_bytes(&domain, digest)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, body, "{label} Q={n} observed payload");
        check_rows(s, label, &sid, &next).await;
        eprintln!(
            "runtime-scale {label} aliases={n} update_us={elapsed} key_bytes={key_bytes} new_body_bytes={} new_chunks=0 rows={changes:?}",
            body.len()
        );
    }
}

pub(super) async fn verify(s: &AppStorage, label: &str, probe: &WriteProbe, fixture: &Fixture) {
    for n in Q {
        let sid = format!("runtime-alias-{n:05}");
        let journal = open(s, &sid).await;
        let expected = versions(&sid, n, true);
        let before = objects(fixture, &sid);
        // A fresh adapter reads, verifies and compares the entire persisted map
        // before deciding whether the same revision may be replayed.
        let started = Instant::now();
        journal
            .commit_file_versions(&sid, expected.clone())
            .await
            .unwrap();
        let cold_ms = started.elapsed().as_millis();
        assert!(
            probe.take_counts().await.is_empty(),
            "{label} Q={n} cold replay wrote rows"
        );
        // Keep the token prefix and generation valid. The immutable full
        // version is the only changed binding, including at a fresh revision.
        let mut entries = expected.entries().clone();
        entries
            .get_mut(TARGET)
            .unwrap()
            .version
            .replace_range(63.., "f");
        for revision in [2, 3] {
            let mut header = expected.header();
            header.revision = revision;
            let invalid = FileVersions::from_parts(header, entries.clone());
            invalid.validate(&sid).unwrap();
            let failure = journal
                .commit_file_versions(&sid, invalid)
                .await
                .unwrap_err();
            assert!(
                matches!(failure, microcrab_session::Error::Config(ref reason) if reason.to_string().contains("revision conflict")),
                "{label} Q={n} revision={revision} unexpected rejection {failure}"
            );
            assert!(
                probe.take_counts().await.is_empty(),
                "{label} Q={n} conflict wrote rows"
            );
        }
        check_rows(s, label, &sid, &expected).await;
        assert!(
            objects(fixture, &sid) == before,
            "{label} Q={n} replay or rejection changed objects"
        );
        eprintln!(
            "runtime-scale {label} aliases={n} cold_replay_ms={cold_ms} conflicts=2 replay_or_conflict_writes=0"
        );
    }
}
