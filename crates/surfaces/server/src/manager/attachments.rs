//! Session-scoped immutable image objects. Only upload authorization mints references;
//! resolving a reference never reads another Session's object directory.
use super::{Manager, now, safe};
use crate::auth::Principal;
use crate::storage::domain::library::{StagedLibraryImage, types::check_byte_budget};
use async_trait::async_trait;
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Error,
    admission::image::{
        AttachmentResolver, ResolvedAttachment, validate_image, validate_image_reader,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempPath;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};
use tokio_util::sync::CancellationToken;

pub(crate) struct AttachmentUpload {
    file: File,
    path: TempPath,
    hash: Sha256,
    byte_length: u64,
    max_object_bytes: usize,
}

impl AttachmentUpload {
    async fn new(root: PathBuf, max_object_bytes: usize) -> Result<Self, Error> {
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&root)?;
            let (file, path) = tempfile::NamedTempFile::new_in(&root)?.into_parts();
            Ok(Self {
                file: File::from_std(file),
                path,
                hash: Sha256::new(),
                byte_length: 0,
                max_object_bytes,
            })
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub(crate) fn byte_length(&self) -> u64 {
        self.byte_length
    }

    pub(crate) async fn write_frame(&mut self, frame: &[u8]) -> Result<(), WireError> {
        let length = self
            .byte_length
            .checked_add(frame.len() as u64)
            .ok_or_else(|| WireError::new("invalid_params", "Attachment byte length overflow"))?;
        let required = usize::try_from(length)
            .map_err(|_| WireError::new("invalid_params", "Attachment byte length overflow"))?;
        check_byte_budget(required, self.max_object_bytes)
            .map_err(super::library::library_wire_error)?;
        self.file
            .write_all(frame)
            .await
            .map_err(|error| safe(error.into()))?;
        self.hash.update(frame);
        self.byte_length = length;
        Ok(())
    }

    async fn finish(
        self,
        media_type: &str,
        max_frame_bytes: usize,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<PreparedUpload, Error> {
        let Self {
            mut file,
            path,
            hash,
            byte_length,
            ..
        } = self;
        file.flush().await?;
        file.sync_all().await?;
        let file = file.into_std().await;
        let media_type = media_type.to_owned();
        tokio::task::spawn_blocking(move || {
            let digest = hash.finalize();
            let extension = extension(&media_type)
                .ok_or_else(|| Error::config("unsupported image media type"))?;
            let library_image = StagedLibraryImage::new(
                file,
                media_type.clone(),
                byte_length,
                digest.into(),
                max_frame_bytes,
            )?;
            let metadata = library_image.metadata();
            let attachment_id = format!("sha256:{digest:x}.{extension}");
            let receipt = json!({
                "attachment_id": attachment_id,
                "media_type": media_type,
                "bytes": byte_length,
                "width": metadata.width,
                "height": metadata.height,
            });
            Ok(PreparedUpload {
                library_image,
                path,
                attachment_id,
                receipt,
                permit,
            })
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

struct PreparedUpload {
    library_image: StagedLibraryImage,
    path: TempPath,
    attachment_id: String,
    receipt: Value,
    permit: tokio::sync::OwnedSemaphorePermit,
}

pub(crate) struct AttachmentDownload {
    pub(crate) media_type: &'static str,
    pub(crate) file: File,
    pub(crate) byte_length: u64,
}

pub(super) struct SessionAttachments {
    root: PathBuf,
    max_frame_bytes: usize,
}
impl SessionAttachments {
    pub(super) fn new(data_dir: &Path, session_id: &str, max_frame_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            root: data_dir
                .join("sessions")
                .join(session_id)
                .join("attachments"),
            max_frame_bytes,
        })
    }
    async fn open_verified(
        &self,
        id: &str,
        cancellation: CancellationToken,
    ) -> Result<AttachmentDownload, Error> {
        let (digest, media_type, leaf) = identity(id)?;
        let digest = digest.to_owned();
        let path = self.root.join(leaf);
        let frame_bytes = self.max_frame_bytes.min(64 * 1024);
        tokio::task::spawn_blocking(move || {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
                return Err(Error::config("attachment is not an ordinary image file"));
            }
            let mut file = std::fs::File::open(path)?;
            let byte_length = file.metadata()?.len();
            let mut hash = Sha256::new();
            let mut buffer = vec![0; frame_bytes];
            let mut remaining = byte_length;
            while remaining != 0 {
                if cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let size = remaining.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..size])?;
                hash.update(&buffer[..size]);
                remaining -= size as u64;
            }
            if file.read(&mut buffer[..1])? != 0 || format!("{:x}", hash.finalize()) != digest {
                return Err(Error::config(
                    "attachment bytes do not match their identity",
                ));
            }
            file.rewind()?;
            validate_image_reader(media_type, &mut file, byte_length)?;
            file.rewind()?;
            let mut file = File::from_std(file);
            file.set_max_buf_size(frame_bytes);
            Ok(AttachmentDownload {
                media_type,
                file,
                byte_length,
            })
        })
        .await
        .map_err(std::io::Error::other)?
    }

    async fn existing_target(&self, id: &str) -> Result<Option<PathBuf>, Error> {
        let (_, _, leaf) = identity(id)?;
        let target = self.root.join(leaf);
        match self.open_verified(id, CancellationToken::new()).await {
            Ok(_) => Ok(None),
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(Some(target))
            }
            Err(error) => Err(error),
        }
    }

    async fn publish(
        &self,
        id: &str,
        staging: &Path,
        target: Option<PathBuf>,
    ) -> Result<(), Error> {
        if let Some(target) = target {
            match tokio::fs::hard_link(staging, target).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    self.open_verified(id, CancellationToken::new()).await?;
                }
                Err(error) => return Err(Error::Io(error)),
            }
        }
        #[cfg(unix)]
        File::open(&self.root).await?.sync_all().await?;
        Ok(())
    }
}

fn extension(media_type: &str) -> Option<&'static str> {
    match microcrab_session::admission::image::image_type(media_type)? {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpeg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}
fn identity(id: &str) -> Result<(&str, &'static str, &str), Error> {
    let invalid = || Error::config("invalid attachment identity");
    let leaf = id.strip_prefix("sha256:").ok_or_else(invalid)?;
    let (digest, extension) = leaf.split_once('.').ok_or_else(invalid)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    let mime = microcrab_session::admission::image::image_type(match extension {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return Err(invalid()),
    })
    .ok_or_else(invalid)?;
    Ok((digest, mime, leaf))
}

#[async_trait]
impl AttachmentResolver for SessionAttachments {
    async fn resolve(
        &self,
        id: &str,
        cancellation: CancellationToken,
    ) -> Result<ResolvedAttachment, Error> {
        let (digest, media_type, leaf) = identity(id)?;
        let path = self.root.join(leaf);
        let read = async {
            let metadata = tokio::fs::symlink_metadata(&path).await?;
            if !metadata.file_type().is_file() {
                return Err(Error::config("attachment is not an ordinary image file"));
            }
            let mut file = tokio::fs::File::open(&path).await?;
            file.set_max_buf_size(self.max_frame_bytes);
            let mut data = Vec::new();
            file.read_to_end(&mut data).await?;
            let mut hash = Sha256::new();
            for chunk in data.chunks(self.max_frame_bytes) {
                hash.update(chunk);
                tokio::task::consume_budget().await;
            }
            if format!("{:x}", hash.finalize()) != digest {
                return Err(Error::config(
                    "attachment bytes do not match their identity",
                ));
            }
            validate_image(media_type, &data)?;
            Ok(ResolvedAttachment {
                media_type: media_type.into(),
                data,
            })
        };
        tokio::select! { biased; _ = cancellation.cancelled() => Err(Error::Cancelled), result = read => result }
    }
}

impl Manager {
    pub(crate) async fn read_attachment(
        &self,
        principal: &Principal,
        id: &str,
        attachment_id: &str,
    ) -> Result<AttachmentDownload, WireError> {
        if principal.expires_at <= now() / 1000 {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        let permit = self
            .permits
            .control
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let record = self.record(&principal.owner, id).await?;
        let attachments = SessionAttachments::new(
            &self.config.data_dir,
            &record.id,
            self.config.max_frame_bytes,
        );
        let attachment_id = attachment_id.to_owned();
        let cancellation = CancellationToken::new();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        self.track(async move {
            let _permit = permit;
            attachments
                .open_verified(&attachment_id, cancellation)
                .await
                .map_err(|error| match error {
                    Error::Io(ref io) if io.kind() != std::io::ErrorKind::NotFound => safe(error),
                    _ => WireError::new("unavailable", "Attachment unavailable"),
                })
        })?
        .await
        .map_err(|_| WireError::new("operation_failed", "Attachment reader failed"))?
    }

    /// Hold normal Manager request capacity while the authenticated body is read.
    pub(crate) async fn authorize_attachment(
        &self,
        principal: &Principal,
        id: &str,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, WireError> {
        if self
            .shutdown
            .closed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(WireError::new("closed", "Manager unavailable"));
        }
        if principal.expires_at <= now() / 1000 {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        let permit = self
            .permits
            .control
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let record = self.record(&principal.owner, id).await?;
        if record.archived {
            return Err(WireError::new("archived", "Session is archived"));
        }
        Ok(permit)
    }

    pub(crate) async fn stage_attachment(&self) -> Result<AttachmentUpload, WireError> {
        // Precommit writes cannot recreate a Session directory during deletion.
        AttachmentUpload::new(
            self.config.data_dir.join("attachment-staging"),
            self.config.personal_library.max_object_bytes,
        )
        .await
        .map_err(safe)
    }

    pub(crate) async fn upload_attachment(
        &self,
        principal: &Principal,
        id: &str,
        media_type: &str,
        upload: AttachmentUpload,
        permit: tokio::sync::OwnedSemaphorePermit,
        check_active: impl FnOnce() -> bool,
    ) -> Result<Value, WireError> {
        let prepared = upload
            .finish(media_type, self.config.max_frame_bytes, permit)
            .await
            .map_err(safe)?;
        if principal.expires_at <= now() / 1000 {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        let record = self.record(&principal.owner, id).await?;
        if record.archived {
            return Err(WireError::new("archived", "Session is archived"));
        }
        // Authorization and capacity precede gate creation. Revalidate after waiting:
        // archive/delete may have retired this Session while the body was uploaded.
        let lifecycle = self.journal_open_gate(&record.id).lock_owned().await;
        let record = self.record(&principal.owner, id).await?;
        if record.archived {
            return Err(WireError::new("archived", "Session is archived"));
        }
        let attachments = SessionAttachments::new(
            &self.config.data_dir,
            &record.id,
            self.config.max_frame_bytes,
        );
        let personal_library = self.personal_library.clone();
        let owner = principal.owner.clone();
        let session_id = record.id.clone();
        let limits = self.effective_library_limits(&owner).await;
        if principal.expires_at <= now() / 1000 || !check_active() {
            return Err(WireError::new("unauthenticated", "Authentication expired"));
        }
        // Retain the effect owner across a disconnected HTTP waiter. Uploaded but
        // unsubmitted objects are inert; no Context or historical node is changed.
        let saved = self
            .track(async move {
                let _lifecycle = lifecycle;
                let PreparedUpload {
                    library_image,
                    path,
                    attachment_id,
                    mut receipt,
                    permit: _permit,
                } = prepared;
                let target = attachments
                    .existing_target(&attachment_id)
                    .await
                    .map_err(safe)?;
                if target.is_some() {
                    tokio::fs::create_dir_all(&attachments.root)
                        .await
                        .map_err(|error| safe(error.into()))?;
                }
                let created = personal_library
                    .create_staged_image(&owner, limits, library_image, &session_id)
                    .await
                    .map_err(super::library::library_wire_error)?;
                // The mount is content-idempotent for this Session. Report the
                // committed reference if publishing its Session object fails.
                let reference_id = created.summary.id;
                attachments.publish(&attachment_id, &path, target).await.map_err(|error| {
                    let cause = safe(error);
                    let mut failure = WireError::new(
                        "storage_unavailable",
                        "Library reference saved but Session attachment publication could not be confirmed",
                    );
                    failure.details = Some(Box::new(json!({
                        "attachment_id": attachment_id,
                        "reference_id": reference_id,
                        "cause": cause,
                    })));
                    failure
                })?;
                receipt["reference_id"] = json!(reference_id);
                Ok::<Value, WireError>(receipt)
            })?
            .await
            .map_err(|_| WireError::new("operation_failed", "Attachment owner failed"))??;
        if let Some(managed) = super::settings::active(self, &record.id).await
            && managed.commands.try_lock().is_ok()
        {
            let _ = managed.session.refresh_references().await;
        }
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn png() -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j7S8AAAAASUVORK5CYII=")
            .unwrap()
    }
    #[tokio::test]
    async fn immutable_objects_are_scoped_verified_and_deduplicated() {
        let dir = tempfile::tempdir().unwrap();
        let first = SessionAttachments::new(dir.path(), "first", 8);
        let second = SessionAttachments::new(dir.path(), "second", 8);
        let data = png();
        let digest = format!("{:x}", Sha256::digest(&data));
        let id = format!("sha256:{digest}.png");
        let (_, _, leaf) = identity(&id).unwrap();
        tokio::fs::create_dir_all(&first.root).await.unwrap();
        tokio::fs::write(first.root.join(leaf), &data)
            .await
            .unwrap();
        assert!(first.existing_target(&id).await.unwrap().is_none());
        let mut download = first
            .open_verified(&id, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(download.byte_length, data.len() as u64);
        assert_eq!(download.file.read_u8().await.unwrap(), data[0]);
        assert_eq!(
            first
                .resolve(&id, CancellationToken::new())
                .await
                .unwrap()
                .data,
            data
        );
        assert!(
            second
                .open_verified(&id, CancellationToken::new())
                .await
                .is_err()
        );
        assert!(
            first
                .open_verified("../first", CancellationToken::new())
                .await
                .is_err()
        );
        tokio::fs::write(first.root.join(leaf), b"tampered")
            .await
            .unwrap();
        assert!(
            first
                .open_verified(&id, CancellationToken::new())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn cancellation_does_not_read_a_reference() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionAttachments::new(dir.path(), "s", 8);
        let token = CancellationToken::new();
        token.cancel();
        let id = format!("sha256:{}.png", "0".repeat(64));
        assert!(matches!(
            store.resolve(&id, token).await,
            Err(Error::Cancelled)
        ));
    }
}
