//! SHA-256 framed append-only WAL for incremental server state.
use microcrab_session::Error;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};

pub(crate) fn reject_symlink_or_dir(path: &Path) -> Result<(), Error> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if microcrab_app_bootstrap::fs::is_symlink_or_reparse(&metadata) => {
            Err(Error::protocol("server WAL path cannot be a symbolic link"))
        }
        Ok(metadata) if !metadata.is_file() => {
            Err(Error::protocol("server WAL path is not an ordinary file"))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn append_frame<T: Serialize>(path: &Path, item: &T) -> Result<(), Error> {
    reject_symlink_or_dir(path)?;
    let payload = serde_json::to_vec(item)?;
    let len = u64::try_from(payload.len())
        .map_err(|_| Error::protocol("server WAL frame length exceeds u64"))?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.lock()?;
    use std::io::{Seek, SeekFrom};
    let start = file.seek(SeekFrom::End(0))?;
    let result = (|| {
        file.write_all(&len.to_le_bytes())?;
        file.write_all(&Sha256::digest(&payload))?;
        file.write_all(&payload)?;
        file.sync_all()
    })();
    if let Err(error) = result {
        file.set_len(start)?;
        file.sync_all()?;
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn read_frames<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, Error> {
    reject_symlink_or_dir(path)?;
    // A complete WAL can be replayed through a read-only handle. A torn tail
    // still requires write access and set_len will report that failure.
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                std::fs::File::open(path)
            } else {
                Err(error)
            }
        });
    let mut file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    file.lock()?;
    let file_len = file.metadata()?.len();
    let mut out = Vec::new();
    let mut offset = 0;
    while file_len - offset >= 40 {
        let mut length = [0; 8];
        let mut expected = [0; 32];
        file.read_exact(&mut length)?;
        file.read_exact(&mut expected)?;
        let len = u64::from_le_bytes(length);
        if len > file_len - offset - 40 {
            break;
        }
        let size = usize::try_from(len)
            .map_err(|_| Error::protocol("server WAL frame exceeds addressable memory"))?;
        let mut payload = vec![0; size];
        file.read_exact(&mut payload)?;
        let actual: [u8; 32] = Sha256::digest(&payload).into();
        if actual != expected {
            return Err(Error::protocol_with_private_reason(
                "server WAL checksum mismatch",
                format!("frame at byte {offset}"),
            ));
        }
        out.push(serde_json::from_slice::<T>(&payload).map_err(|error| {
            // Deserializer error text can contain stored values.
            Error::protocol_with_private_reason(
                "server WAL invalid record",
                format!(
                    "invalid record at byte {offset} ({:?}, line {}, column {})",
                    error.classify(),
                    error.line(),
                    error.column()
                ),
            )
        })?);
        offset += 40 + len;
    }
    if offset != file_len {
        file.set_len(offset)?;
        file.sync_all()?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_removes_incomplete_header_and_payload_before_the_next_append() {
        let dir = tempfile::tempdir().unwrap();
        for remaining in [3, 41] {
            let path = dir.path().join(remaining.to_string());
            append_frame(&path, &"first").unwrap();
            let boundary = path.metadata().unwrap().len();
            append_frame(&path, &"partial").unwrap();
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(boundary + remaining)
                .unwrap();
            assert_eq!(read_frames::<String>(&path).unwrap(), ["first"]);
            append_frame(&path, &"last").unwrap();
            assert_eq!(read_frames::<String>(&path).unwrap(), ["first", "last"]);
        }
    }

    #[test]
    fn corrupt_complete_records_fail_replay_without_changing_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        append_frame(&path, &"wrong type").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(
            read_frames::<u32>(&path)
                .unwrap_err()
                .public_protocol_reason()
                == Some("server WAL invalid record")
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        bytes[8] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(
            read_frames::<String>(&path)
                .unwrap_err()
                .public_protocol_reason()
                == Some("server WAL checksum mismatch")
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
