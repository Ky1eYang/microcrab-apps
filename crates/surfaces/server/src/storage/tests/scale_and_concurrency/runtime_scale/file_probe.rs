//! Observe committed WAL deltas independently of the writer's counters.
//! The isolated workload samples after publication. Content files live outside
//! the WAL and are checked separately by the body and alias probes.
use microcrab_storage::ir::Digest32;
use serde::de::IgnoredAny;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(crate) struct FileProbe {
    root: PathBuf,
    // A generation switch truncates the WAL and subsequent frames start at 0.
    cursor: Mutex<(u64, u64)>,
}

fn generation(root: &Path) -> u64 {
    let meta = std::fs::read(root.join("meta.json")).unwrap();
    serde_json::from_slice::<serde_json::Value>(&meta).unwrap()["generation"]
        .as_u64()
        .unwrap()
}

impl FileProbe {
    pub(crate) fn install(root: &Path) -> Self {
        let wal = root.join("wal.log");
        let offset = if wal.try_exists().unwrap() {
            wal.metadata().unwrap().len()
        } else {
            0
        };
        Self {
            root: root.to_owned(),
            cursor: Mutex::new((generation(root), offset)),
        }
    }

    pub(crate) fn take_counts(&self) -> BTreeMap<(String, String), usize> {
        let mut counts = BTreeMap::new();
        let mut cursor = self.cursor.lock().unwrap();
        let current = generation(&self.root);
        if current != cursor.0 {
            *cursor = (current, 0);
        }
        let path = self.root.join("wal.log");
        if !path.try_exists().unwrap() {
            assert_eq!(cursor.1, 0, "WAL disappeared within a generation");
            return counts;
        }
        let mut wal = File::open(path).unwrap();
        let end = wal.metadata().unwrap().len();
        assert!(cursor.1 <= end, "WAL shrank within a generation");
        wal.seek(SeekFrom::Start(cursor.1)).unwrap();
        while cursor.1 < end {
            let mut header = [0; 48];
            wal.read_exact(&mut header).unwrap();
            assert_eq!(&header[..8], b"MCF3WAL\0");
            let len = u64::from_le_bytes(header[8..16].try_into().unwrap());
            assert!(len <= end - cursor.1 - 48);
            let mut body = vec![0; usize::try_from(len).unwrap()];
            wal.read_exact(&mut body).unwrap();
            assert_eq!(
                Digest32::of_bytes(&body).as_bytes().as_slice(),
                &header[16..]
            );
            let deltas: Vec<BTreeMap<String, BTreeMap<String, IgnoredAny>>> =
                serde_json::from_slice(&body).unwrap();
            for row in deltas {
                assert_eq!(row.len(), 1);
                let (scope, inner) = row.iter().next().unwrap();
                assert!(
                    matches!(scope.as_str(), "Runtime" | "Server"),
                    "unexpected WAL delta envelope: {scope}"
                );
                assert_eq!(inner.len(), 1);
                let tag = inner.keys().next().unwrap().as_str();
                let table = match tag {
                    "HistoryNode" => "history_nodes",
                    "JournalHead" => "journal_heads",
                    "JournalCommit" => "journal_commits",
                    "RedoLink" => "redo_links",
                    "InboxHead" => "inbox_heads",
                    "InboxMessage" => "inbox_messages",
                    "FileVersion" => "file_versions",
                    "MutationState" => "mutation_state",
                    "MutationBarrier" => "mutation_barriers",
                    "OwnerBytes" => "owners",
                    "Session" | "PurgeSession" => "sessions",
                    "Operation" | "OperationRemoved" => "operations",
                    // Keep unanticipated changes visible to the exact write-set check.
                    other => other,
                };
                let op = if tag.ends_with("Removed") || tag == "PurgeSession" {
                    "DELETE"
                } else {
                    "UPSERT"
                };
                *counts.entry((table.to_owned(), op.to_owned())).or_default() += 1;
            }
            cursor.1 += 48 + len;
        }
        counts
    }
}
