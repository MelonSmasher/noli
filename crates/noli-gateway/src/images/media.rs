use crate::canonical::{GatewayError, MediaRef, MediaSource};
use crate::ids::{AttemptId, RequestId};
use crate::ledger::store::GatewayStore;
use crate::store::StoreError;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub struct MediaLimits {
    pub max_image_bytes: usize,
    pub max_response_bytes: usize,
    pub max_total_bytes: u64,
    pub max_files: usize,
    pub retention_ms: i64,
}
impl Default for MediaLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: 16 * 1024 * 1024,
            max_response_bytes: 32 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
            max_files: 1024,
            retention_ms: 7 * 24 * 60 * 60 * 1000,
        }
    }
}
#[derive(Debug, Clone)]
pub struct StoredImage {
    pub media: MediaRef,
    pub byte_len: u64,
}

/// Files are private, immutable and named by generated UUIDs, never client paths.
/// A single lock serializes disk quota reservations and database publication.
pub struct MediaStore {
    store: Arc<GatewayStore>,
    directory: PathBuf,
    limits: MediaLimits,
    lock: Mutex<()>,
}
impl std::fmt::Debug for MediaStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaStore")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}
impl MediaStore {
    pub fn open(store: Arc<GatewayStore>, limits: MediaLimits) -> Result<Self, GatewayError> {
        if limits.max_image_bytes == 0
            || limits.max_response_bytes < limits.max_image_bytes
            || limits.max_total_bytes < limits.max_image_bytes as u64
            || limits.max_files == 0
            || limits.retention_ms <= 0
        {
            return Err(GatewayError::Internal);
        }
        let directory = store
            .path()
            .parent()
            .ok_or(GatewayError::Internal)?
            .join("media");
        std::fs::create_dir_all(&directory).map_err(internal)?;
        if std::fs::symlink_metadata(&directory)
            .map_err(internal)?
            .file_type()
            .is_symlink()
        {
            return Err(GatewayError::Internal);
        }
        noli_platform::fs::set_private(&directory).map_err(internal)?;
        let media = Self {
            store,
            directory,
            limits,
            lock: Mutex::new(()),
        };
        media.reconcile()?;
        // Enforces capacity once for limits that changed since the last run;
        // afterwards every reservation keeps the store within them.
        {
            let _guard = media.lock.lock();
            media.make_room(crate::auth::lifecycle::now_ms(), 0, 0, true)?;
        }
        Ok(media)
    }
    pub fn limits(&self) -> MediaLimits {
        self.limits
    }
    fn reconcile(&self) -> Result<(), GatewayError> {
        // Recovery removes uncommitted private image files, never arbitrary names.
        for entry in std::fs::read_dir(&self.directory).map_err(internal)? {
            let entry = entry.map_err(internal)?;
            let name = entry.file_name().into_string().map_err(internal)?;
            if !valid_id(&name) {
                return Err(GatewayError::Internal);
            }
            let lookup = name.clone();
            let known = self
                .store
                .read_blocking(move |conn| {
                    conn.query_row(
                        "SELECT 1 FROM image_media WHERE id=?1",
                        [lookup],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(database)
                })
                .map_err(internal)?
                .is_some();
            if !known {
                std::fs::remove_file(entry.path()).map_err(internal)?;
            }
        }
        // Eviction unlinks files before deleting their rows; a crash between
        // the two leaves rows without files. Drop them once at startup.
        let ids = self
            .store
            .read_blocking(|conn| {
                conn.prepare("SELECT id FROM image_media").map_err(database)?
                    .query_map([], |r| r.get::<_, String>(0)).map_err(database)?
                    .collect::<Result<Vec<_>, _>>().map_err(database)
            })
            .map_err(internal)?;
        let missing: Vec<String> = ids
            .into_iter()
            .filter(|id| valid_id(id) && std::fs::symlink_metadata(self.directory.join(id)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
            .collect();
        if !missing.is_empty() {
            self.store
                .write_blocking(move |conn| {
                    let tx = conn.transaction().map_err(database)?;
                    {
                        let mut delete = tx.prepare("DELETE FROM image_media WHERE id=?1").map_err(database)?;
                        for id in missing {
                            delete.execute([id]).map_err(database)?;
                        }
                    }
                    tx.commit().map_err(database)
                })
                .map_err(internal)?;
        }
        Ok(())
    }
    /// Public for deterministic retention scheduling and tests; no request needed.
    pub fn prune(&self, now_ms: i64) -> Result<(), GatewayError> {
        let _guard = self.lock.lock();
        self.make_room(now_ms, 0, 0, false)
    }
    /// Removes expired media (an indexed range, usually empty) and, when
    /// reserving space, the oldest live media beyond the limits. Files go
    /// first; their rows are deleted in one transaction, including after a
    /// later file failure, so a row never outlives an unlinked file.
    fn make_room(&self, now_ms: i64, bytes: u64, files: usize, enforce: bool) -> Result<(), GatewayError> {
        let limits = self.limits;
        let victims = self
            .store
            .read_blocking(move |conn| {
                let mut victims = conn
                    .prepare("SELECT id FROM image_media WHERE expires_ms<=?1")
                    .map_err(database)?
                    .query_map([now_ms], |r| r.get::<_, String>(0))
                    .map_err(database)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(database)?;
                if !enforce && bytes == 0 && files == 0 {
                    return Ok(victims);
                }
                let (count, total): (i64, i64) = conn
                    .query_row("SELECT count(*),COALESCE(SUM(byte_len),0) FROM image_media WHERE expires_ms>?1", [now_ms], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(database)?;
                let (mut count, mut total) = (count as usize, total as u64);
                if total.saturating_add(bytes) <= limits.max_total_bytes
                    && count.saturating_add(files) <= limits.max_files
                {
                    return Ok(victims);
                }
                let mut oldest = conn
                    .prepare("SELECT id,byte_len FROM image_media WHERE expires_ms>?1 ORDER BY created_ms,id")
                    .map_err(database)?;
                let mut rows = oldest.query([now_ms]).map_err(database)?;
                while total.saturating_add(bytes) > limits.max_total_bytes
                    || count.saturating_add(files) > limits.max_files
                {
                    let Some(row) = rows.next().map_err(database)? else { break };
                    victims.push(row.get(0).map_err(database)?);
                    total = total.saturating_sub(row.get::<_, i64>(1).map_err(database)? as u64);
                    count -= 1;
                }
                Ok(victims)
            })
            .map_err(internal)?;
        if victims.is_empty() {
            return Ok(());
        }
        let mut removed = Vec::with_capacity(victims.len());
        let mut failure = None;
        for id in victims {
            if !valid_id(&id) {
                failure = Some(GatewayError::Internal);
                break;
            }
            match std::fs::remove_file(self.directory.join(&id)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    failure = Some(internal(e));
                    break;
                }
            }
            removed.push(id);
        }
        if !removed.is_empty() {
            self.store
                .write_blocking(move |conn| {
                    let tx = conn.transaction().map_err(database)?;
                    {
                        let mut delete = tx.prepare("DELETE FROM image_media WHERE id=?1").map_err(database)?;
                        for id in removed {
                            delete.execute([id]).map_err(database)?;
                        }
                    }
                    tx.commit().map_err(database)
                })
                .map_err(internal)?;
        }
        failure.map_or(Ok(()), Err)
    }
    pub fn put(
        &self,
        request: &RequestId,
        attempt: &AttemptId,
        data: &[u8],
        mime: &str,
        now_ms: i64,
    ) -> Result<StoredImage, GatewayError> {
        if data.len() > self.limits.max_image_bytes {
            return Err(GatewayError::PayloadTooLarge {
                limit: self.limits.max_image_bytes as u64,
            });
        }
        if !valid_image(data, mime) {
            return Err(crate::protocol::invalid());
        }
        let _guard = self.lock.lock();
        self.make_room(now_ms, data.len() as u64, 1, false)?;
        self.put_locked(request, attempt, data, mime, now_ms)
    }
    pub(super) fn put_many(
        &self,
        request: &RequestId,
        attempt: &AttemptId,
        images: &[(&[u8], &str)],
        now_ms: i64,
    ) -> Result<Vec<StoredImage>, GatewayError> {
        let mut bytes = 0u64;
        for (data, mime) in images {
            if data.len() > self.limits.max_image_bytes || !valid_image(data, mime) {
                return Err(crate::protocol::invalid());
            }
            bytes = bytes
                .checked_add(data.len() as u64)
                .ok_or(GatewayError::Internal)?;
        }
        if bytes > self.limits.max_total_bytes || images.len() > self.limits.max_files {
            return Err(GatewayError::PayloadTooLarge {
                limit: self.limits.max_total_bytes,
            });
        }
        let _guard = self.lock.lock();
        self.make_room(now_ms, bytes, images.len(), false)?;
        images
            .iter()
            .map(|(data, mime)| self.put_locked(request, attempt, data, mime, now_ms))
            .collect()
    }
    fn put_locked(
        &self,
        request: &RequestId,
        attempt: &AttemptId,
        data: &[u8],
        mime: &str,
        now_ms: i64,
    ) -> Result<StoredImage, GatewayError> {
        let id = uuid::Uuid::now_v7().to_string();
        let path = self.directory.join(&id);
        let mut options = noli_platform::fs::PrivateOpenOptions::new();
        options.create_new(true).write(true);
        let write = (|| {
            let mut file = options.open(&path)?;
            file.write_all(data)?;
            file.sync_all()
        })();
        if let Err(error) = write {
            let _ = std::fs::remove_file(&path);
            return Err(internal(error));
        }
        let request = request.clone();
        let attempt = attempt.clone();
        let saved = id.clone();
        let mime_owned = mime.to_owned();
        let byte_len = data.len() as u64;
        let expires = now_ms.saturating_add(self.limits.retention_ms);
        if let Err(error) = self.store.write_blocking(move |conn| {
            conn.execute("INSERT INTO image_media(id,request_id,attempt_id,media_type,byte_len,created_ms,expires_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![saved,request.as_str(),attempt.as_str(),mime_owned,byte_len as i64,now_ms,expires]).map_err(database)?; Ok(())
        }) { let _ = std::fs::remove_file(path); return Err(internal(error)); }
        Ok(StoredImage {
            media: MediaRef {
                source: MediaSource::Stored {
                    media_id: id,
                    media_type: mime.into(),
                },
                revised_prompt: None,
            },
            byte_len,
        })
    }
    /// Request-scoped reads cannot cross callers by guessing another media UUID.
    pub fn get(
        &self,
        request: &RequestId,
        id: &str,
        now_ms: i64,
    ) -> Result<Option<Vec<u8>>, GatewayError> {
        if !valid_id(id) {
            return Ok(None);
        }
        let _guard = self.lock.lock();
        self.make_room(now_ms, 0, 0, false)?;
        let request = request.clone();
        let lookup = id.to_owned();
        let length = self.store.read_blocking(move |conn| conn.query_row("SELECT byte_len FROM image_media WHERE id=?1 AND request_id=?2 AND expires_ms>?3", params![lookup,request.as_str(),now_ms], |r| r.get::<_,i64>(0).map(|n| n as u64)).optional().map_err(database)).map_err(internal)?;
        let Some(length) = length else {
            return Ok(None);
        };
        let path = self.directory.join(id);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            // Unlinked by an eviction interrupted before its rows were
            // deleted: the image is gone, exactly as if it had been evicted.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(internal(error)),
        };
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() != length
            || length > self.limits.max_image_bytes as u64
        {
            return Err(GatewayError::Internal);
        }
        let mut data = Vec::with_capacity(length as usize);
        noli_platform::fs::open(path)
            .map_err(internal)?
            .take(length + 1)
            .read_to_end(&mut data)
            .map_err(internal)?;
        if data.len() as u64 != length {
            return Err(GatewayError::Internal);
        }
        Ok(Some(data))
    }
}
fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}
pub(super) fn valid_image(data: &[u8], mime: &str) -> bool {
    match mime {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(b"\xff\xd8\xff"),
        "image/webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}
pub(super) fn image_mime(data: &[u8]) -> Option<&'static str> {
    ["image/png", "image/jpeg", "image/webp"]
        .into_iter()
        .find(|mime| valid_image(data, mime))
}
fn database(_: rusqlite::Error) -> StoreError {
    StoreError::Database("image metadata operation failed".into())
}
fn internal<T>(_: T) -> GatewayError {
    GatewayError::Internal
}
